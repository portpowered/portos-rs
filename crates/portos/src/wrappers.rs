//! The common tasks, as one call each: find endpoints, send a capability message, read an
//! attribute, manage subscriptions. Everything here is built on the generated operations.
use crate::{Attribute, CapabilityMessage, Client, Error, models as m, params as p};
use serde::{Serialize, de::DeserializeOwned};

/// Who a message goes to: an endpoint, a group, a plugin, a system, or every endpoint a
/// query matches.
#[derive(Clone, Debug, PartialEq)]
pub struct Target(m::CreateMessageTarget);

impl Target {
    fn new(kind: m::CreateMessageTargetType, id: &str) -> Self {
        Self(m::CreateMessageTarget {
            id: Some(id.to_owned()),
            r#type: Some(kind),
            ..Default::default()
        })
    }

    #[must_use]
    pub fn endpoint(id: &str) -> Self {
        Self::new(m::CreateMessageTargetType::Endpoint, id)
    }

    #[must_use]
    pub fn group(id: &str) -> Self {
        Self::new(m::CreateMessageTargetType::Group, id)
    }

    #[must_use]
    pub fn plugin(id: &str) -> Self {
        Self::new(m::CreateMessageTargetType::Plugin, id)
    }

    #[must_use]
    pub fn system(id: &str) -> Self {
        Self::new(m::CreateMessageTargetType::System, id)
    }

    /// Every endpoint the query matches.
    #[must_use]
    pub fn query(query: m::Query) -> Self {
        Self(m::CreateMessageTarget {
            query: Some(query),
            ..Default::default()
        })
    }

    /// Pins one advertised provider route of the target.
    #[must_use]
    pub fn via_route(mut self, route_id: &str) -> Self {
        self.0.route_id = Some(route_id.to_owned());
        self
    }
}

impl From<&m::Endpoint> for Target {
    fn from(endpoint: &m::Endpoint) -> Self {
        Self::endpoint(&endpoint.id)
    }
}

impl From<Target> for m::CreateMessageTarget {
    fn from(target: Target) -> Self {
        target.0
    }
}

/// How long one `getMessageRequest` long poll may wait, in seconds (the server cap).
const WAIT_SECONDS: u32 = 30;
/// Long polls before [`Client::wait_for_result`] returns the request as it stands.
const MAX_POLLS: u32 = 20;

/// Whether a message request reached a final status.
#[must_use]
pub fn is_final(request: &m::MessageRequest) -> bool {
    matches!(
        request.status,
        m::MessageRequestStatus::Succeeded
            | m::MessageRequestStatus::PartiallySucceeded
            | m::MessageRequestStatus::Failed
    )
}

/// Splits `<namespace>/<principalType>/<principalId>/<collection>/<id>` resource ids.
fn resource_path(id: &str, collection: &str) -> Result<[String; 4], Error> {
    let parts: Vec<&str> = id.split('/').collect();
    match parts.as_slice() {
        [namespace, principal_type, principal_id, kind, item]
            if *kind == collection && parts.iter().all(|part| !part.is_empty()) =>
        {
            Ok([namespace, principal_type, principal_id, item].map(|part| (*part).to_owned()))
        }
        _ => Err(Error::Config(format!("not a {collection} id: {id}"))),
    }
}

impl Client {
    /// Every endpoint the caller can see, following all pages.
    ///
    /// # Errors
    ///
    /// The first failing page.
    pub async fn list_endpoints(&self) -> Result<Vec<m::Endpoint>, Error> {
        self.endpoints()
            .list_endpoints_pages(p::ListEndpointsParams::default())
            .all_items()
            .await
    }

    /// Endpoints matching a query expression (`POST /endpoint-query`), following all pages.
    ///
    /// # Errors
    ///
    /// The first failing page.
    pub async fn query_endpoints(&self, query: m::Query) -> Result<Vec<m::Endpoint>, Error> {
        let mut request = m::EndpointQueryRequest {
            query,
            ..Default::default()
        };
        let mut endpoints = Vec::new();
        loop {
            let page = self.endpoints().endpoint_query(&request).await?;
            endpoints.extend(page.results);
            let next = page
                .pagination_context
                .and_then(|context| context.next_token)
                .filter(|token| !token.is_empty());
            let sent = request
                .pagination_context
                .as_ref()
                .and_then(|context| context.next_token.clone());
            match next {
                Some(token) if Some(&token) != sent.as_ref() => {
                    request
                        .pagination_context
                        .get_or_insert_with(Default::default)
                        .next_token = Some(token);
                }
                _ => return Ok(endpoints),
            }
        }
    }

    /// Endpoints whose name is exactly `name`.
    ///
    /// # Errors
    ///
    /// As [`Client::query_endpoints`].
    pub async fn find_endpoints_by_name(&self, name: &str) -> Result<Vec<m::Endpoint>, Error> {
        self.query_endpoints(name_query(name)).await
    }

    /// Sends a capability message as a durable message request (`POST /message-requests`,
    /// with a fresh `Idempotency-Key`). The server picks how long to wait for the device;
    /// follow up with [`Client::wait_for_result`] when the returned status is not final.
    ///
    /// ```no_run
    /// # async fn run(client: portos::Client) -> Result<(), portos::Error> {
    /// use portos::capabilities::brightness;
    /// let request = client.control(portos::Target::endpoint("me/ep/lamp"), &brightness::set_brightness(40)).await?;
    /// let done = client.wait_for_result(&request).await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Api`] when Port OS refuses the request (see `upsertMessageRequest`).
    pub async fn control<P: Serialize>(
        &self,
        target: Target,
        message: &CapabilityMessage<P>,
    ) -> Result<m::MessageRequest, Error> {
        self.control_with(target, message, None).await
    }

    /// [`Client::control`] with an explicit response type (`SYNC` waits for the device,
    /// `FIRE_FORGET` does not).
    ///
    /// # Errors
    ///
    /// As [`Client::control`].
    pub async fn control_with<P: Serialize>(
        &self,
        target: Target,
        message: &CapabilityMessage<P>,
        response_type: Option<m::CreateMessageRequestResponseType>,
    ) -> Result<m::MessageRequest, Error> {
        let message = serde_json::to_value(message).map_err(|error| Error::Encode(error.to_string()))?;
        let request = m::CreateMessageRequest {
            message: m::CapabilityRequestMessage(message),
            response_type,
            target: target.into(),
        };
        self.messages()
            .upsert_message_request(&p::UpsertMessageRequestParams::default(), &request)
            .await
    }

    /// Waits until a message request is final (succeeded, partially succeeded or failed),
    /// long-polling `getMessageRequest` with its `ETag`. Returns the request as it stands
    /// after a bounded number of polls if it is still running then.
    ///
    /// # Errors
    ///
    /// The first failing poll.
    pub async fn wait_for_result(&self, request: &m::MessageRequest) -> Result<m::MessageRequest, Error> {
        let mut current = request.clone();
        let mut etag = None;
        for _ in 0..MAX_POLLS {
            if is_final(&current) {
                break;
            }
            let params = p::GetMessageRequestParams {
                id: current.id.clone(),
                prefer: etag.is_some().then(|| format!("wait={WAIT_SECONDS}")),
                if_none_match: etag.clone(),
            };
            if let Some(tagged) = self.messages().get_message_request_with_etag(&params).await? {
                current = tagged.value;
                etag = tagged.etag;
            }
        }
        Ok(current)
    }

    /// One endpoint with its attribute state (`expand=interfaces.attributes`), or `None`.
    ///
    /// # Errors
    ///
    /// The request's error.
    pub async fn endpoint_state(&self, endpoint_id: &str) -> Result<Option<m::Endpoint>, Error> {
        let params = p::ListEndpointsParams {
            id: Some(endpoint_id.to_owned()),
            expand: Some(vec![m::ListEndpointsExpandItem::InterfacesAttributes]),
            ..Default::default()
        };
        let page = self.endpoints().list_endpoints(&params).await?;
        Ok(page.results.into_iter().find(|endpoint| endpoint.id == endpoint_id))
    }

    /// Reads one attribute of an endpoint, such as `power::attributes::POWER`.
    /// `None` when the endpoint does not exist or does not report the attribute.
    ///
    /// # Errors
    ///
    /// The request's error, or [`Error::Decode`] when the value does not match the type.
    pub async fn read_attribute<T: DeserializeOwned>(
        &self,
        endpoint_id: &str,
        attribute: Attribute<T>,
    ) -> Result<Option<T>, Error> {
        match self.endpoint_state(endpoint_id).await? {
            Some(endpoint) => attribute_of(&endpoint, attribute).transpose(),
            None => Ok(None),
        }
    }

    /// Every subscription the caller owns, following all pages.
    ///
    /// # Errors
    ///
    /// The first failing page.
    pub async fn list_subscriptions(&self) -> Result<Vec<m::Subscription>, Error> {
        self.subscriptions()
            .list_subscriptions_pages(p::ListSubscriptionsParams::default())
            .all_items()
            .await
    }

    /// Creates a subscription (no `id`) and returns it with its id and etag.
    ///
    /// # Errors
    ///
    /// The request's error.
    pub async fn create_subscription(&self, subscription: m::SubscriptionInput) -> Result<m::Subscription, Error> {
        let request = m::UpsertSubscriptionRequest { subscription };
        self.subscriptions()
            .upsert_subscription(&p::UpsertSubscriptionParams::default(), &request)
            .await
    }

    /// Deletes a subscription by its full id (`<namespace>/<principalType>/<principalId>/subscriptions/<id>`),
    /// reading its current etag first for `If-Match`.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] for an id of another shape, or the requests' error.
    pub async fn delete_subscription(&self, subscription_id: &str) -> Result<(), Error> {
        let [namespace, principal_type, principal_id, subscription_id] =
            resource_path(subscription_id, "subscriptions")?;
        let get = p::GetSubscriptionParams {
            namespace: namespace.clone(),
            principal_type: principal_type.clone(),
            principal_id: principal_id.clone(),
            subscription_id: subscription_id.clone(),
            ..Default::default()
        };
        let current = self.subscriptions().get_subscription(&get).await?;
        let params = p::DeleteSubscriptionParams {
            namespace,
            principal_type,
            principal_id,
            subscription_id,
            idempotency_key: None,
            if_match: quoted(&current.etag),
        };
        self.subscriptions().delete_subscription(&params).await
    }
}

/// A query matching the exact endpoint name.
#[must_use]
pub fn name_query(name: &str) -> m::Query {
    m::Query {
        r#match: Some(m::QueryComparator {
            key: Some("name".to_owned()),
            value: Some(name.to_owned()),
        }),
        ..Default::default()
    }
}

/// An etag as an `If-Match` value: body `etag` fields may come without the quotes the header needs.
#[must_use]
pub fn quoted(etag: &str) -> String {
    if etag.starts_with('"') || etag.starts_with("W/") {
        etag.to_owned()
    } else {
        format!("\"{etag}\"")
    }
}

/// Finds an attribute in an endpoint's state (top-level `attributes` first, then its
/// interface's `attributes`) and decodes it.
#[must_use]
pub fn attribute_of<T: DeserializeOwned>(endpoint: &m::Endpoint, attribute: Attribute<T>) -> Option<Result<T, Error>> {
    let top = endpoint
        .attributes
        .iter()
        .flatten()
        .find(|state| state.name == attribute.name() && state.namespace == attribute.namespace());
    let value = if let Some(state) = top {
        state.value.clone()
    } else {
        let interface = attribute.namespace().rsplit('/').next().unwrap_or_default();
        endpoint
            .interfaces
            .iter()
            .filter(|candidate| candidate.name == interface || candidate.name == attribute.namespace())
            .flat_map(|candidate| candidate.attributes.iter().flatten())
            .find(|state| state.name == attribute.name())
            .and_then(|state| state.value.clone())
    }?;
    let value = serde_json::Value::Object(value.into_iter().collect());
    Some(attribute.decode(&value))
}

#[cfg(test)]
mod tests;
