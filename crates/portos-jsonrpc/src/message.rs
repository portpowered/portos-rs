//! Envelope projection. Payload-bearing types deliberately do not implement
//! Debug or Display. A remote error's text and data are kept for the caller
//! (see [`crate::RemoteError`]) but never appear in diagnostics.
use crate::{Dialect, Error};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Request ids are signed integers or strings.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(untagged)]
pub enum RequestId {
    Number(i64),
    Text(String),
}

/// One inbound envelope. Notifications keep the raw envelope so callers can
/// project known methods and still pass unknown ones on unchanged.
pub enum Message {
    Request {
        id: RequestId,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
        raw: Value,
    },
    Response {
        id: RequestId,
        result: Value,
    },
    Failure {
        id: RequestId,
        code: i64,
        /// The dialect classed this error as transient.
        retryable: bool,
        /// The error's `message` member.
        message: String,
        /// The error's optional `data` member.
        data: Option<Value>,
    },
}

/// Decode one serialized envelope.
///
/// # Errors
/// Returns a payload-free error for malformed or ambiguous envelopes.
pub fn decode<D: Dialect>(bytes: &[u8]) -> Result<Message, Error> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| Error::Malformed)?;
    decode_value::<D>(value)
}

/// Project an in-memory envelope into the same request and event types.
///
/// # Errors
/// Returns a payload-free error for malformed or ambiguous envelopes,
/// including a `jsonrpc` member the dialect does not expect.
pub fn decode_value<D: Dialect>(value: Value) -> Result<Message, Error> {
    let object = value.as_object().ok_or(Error::Malformed)?;
    if object.get("jsonrpc").map(Value::as_str) != D::VERSION.map(Some) {
        return Err(Error::Malformed);
    }
    let id = object
        .get("id")
        .map(|id| serde_json::from_value(id.clone()))
        .transpose()
        .map_err(|_| Error::Malformed)?;
    let result = object.get("result");
    let failure = object.get("error");
    if let Some(method) = object.get("method") {
        if result.is_some() || failure.is_some() {
            return Err(Error::Malformed);
        }
        let method = method.as_str().ok_or(Error::Malformed)?.to_owned();
        let params = object.get("params").cloned().unwrap_or(Value::Null);
        return Ok(match id {
            Some(id) => Message::Request { id, method, params },
            None => Message::Notification {
                method,
                params,
                raw: value,
            },
        });
    }
    let id = id.ok_or(Error::Malformed)?;
    match (result, failure) {
        (Some(result), None) => Ok(Message::Response {
            id,
            result: result.clone(),
        }),
        (None, Some(error)) => {
            let code = error.get("code").and_then(Value::as_i64).ok_or(Error::Malformed)?;
            let message = error.get("message").and_then(Value::as_str).ok_or(Error::Malformed)?;
            let retryable = D::transient(code, message);
            Ok(Message::Failure {
                id,
                code,
                retryable,
                message: message.to_owned(),
                data: error.get("data").cloned(),
            })
        }
        _ => Err(Error::Malformed),
    }
}

/// An outbound request. `jsonrpc` is first and present only when the dialect
/// sends it, so the Codex dialect's bytes are `{"id":…,"method":…,"params":…}`.
#[derive(Serialize)]
pub(crate) struct Request<'a, T> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jsonrpc: Option<&'static str>,
    pub id: &'a RequestId,
    pub method: &'a str,
    pub params: &'a T,
}

/// An outbound reply to a server request.
#[derive(Serialize)]
pub(crate) struct Reply<'a, T> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jsonrpc: Option<&'static str>,
    pub id: &'a RequestId,
    pub result: &'a T,
}

/// An outbound error reply to a server request.
#[derive(Serialize)]
pub(crate) struct ErrorReply<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jsonrpc: Option<&'static str>,
    pub id: &'a RequestId,
    pub error: ErrorBody<'a>,
}

#[derive(Serialize)]
pub(crate) struct ErrorBody<'a> {
    pub code: i64,
    pub message: &'a str,
}

/// An outbound method-only notification.
#[derive(Serialize)]
pub(crate) struct Notification<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jsonrpc: Option<&'static str>,
    pub method: &'a str,
}
