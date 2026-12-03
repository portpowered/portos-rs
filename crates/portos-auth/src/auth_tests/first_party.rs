//! T3 first-party clients: a fixed built-in client id, the device-code grant,
//! no registration, and one sign-in for the REST and MCP audiences.
use super::{
    endpoint::SCOPES,
    registration::{EPOCH, REGISTER},
    *,
};
use crate::{DESKTOP_CLIENT_ID, EndpointTokenSource, FileStore};
use serde_json::{Value, json};

fn first_party(mock: &Mock, directory: &std::path::Path) -> AuthOptions<LinkClient> {
    AuthOptions {
        resource_url: format!("{}/mcp", mock.base),
        client_id: LinkClient::FirstParty(DESKTOP_CLIENT_ID.into()),
        scopes: SCOPES.iter().map(|scope| (*scope).into()).collect(),
        storage_dir: directory.into(),
        request_timeout: Duration::from_secs(2),
    }
}

async fn link(client: &Arc<AuthClient>) {
    let link = drive(client.begin_link()).await.unwrap();
    let task = start_approval(client.clone(), link).await;
    advance(Duration::from_secs(5)).await;
    drive(task).await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn t3_first_party_client_signs_in_for_both_audiences_without_registration() {
    let mock = Mock::start().await;
    mock.set_epoch(EPOCH);
    mock.enable_endpoint_audience().unwrap();
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("grant.json");
    let client = drive(AuthClient::open_configured(
        first_party(&mock, home.path()),
        Some(EPOCH),
        None,
    ))
    .await;
    let client = Arc::new(client.unwrap());
    // The fixed id is committed before any sign-in, as an explicit client's is.
    let unlinked: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(unlinked["client_id"], DESKTOP_CLIENT_ID);
    assert_eq!(drive(client.endpoint_unready(&mock.base)).await, Some("unlinked"));
    link(&client).await;
    assert_eq!(mock.count(REGISTER), 0);
    let mcp = format!("{}/mcp", mock.base);
    {
        let state = mock.state.lock().unwrap();
        let request = state.requests.iter().find(|r| r.path == "/custom/link").unwrap();
        assert_eq!(request.form["client_id"], DESKTOP_CLIENT_ID);
        let resources: Vec<_> = request.form_all.iter().filter(|(k, _)| k == "resource").collect();
        assert_eq!(
            resources,
            [
                &("resource".into(), mock.base.clone()),
                &("resource".into(), mcp.clone())
            ]
        );
        let token = state.requests.iter().find(|r| r.path == "/custom/token").unwrap();
        assert_eq!(token.form["client_id"], DESKTOP_CLIENT_ID);
        assert_eq!(token.form["resource"], mcp);
    }
    let record: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(record["client_id"], DESKTOP_CLIENT_ID);
    assert!(record.get("registration").is_none());
    assert_eq!(record["grant"]["resources"], json!([mock.base, mcp]));
    assert_eq!(drive(client.endpoint_unready(&mock.base)).await, None);
    let endpoint = client.endpoint_grant(&mock.base).unwrap();
    let rest = drive(endpoint.access_token()).await.unwrap();
    assert_eq!(rest.expose(), "endpoint-access-2");
    assert_eq!(drive(mock.resource(rest.expose())).await, 401);
    let bearer = drive(client.access_token()).await.unwrap();
    assert_eq!(drive(mock.resource(bearer.expose())).await, 200);
}

#[tokio::test(start_paused = true)]
async fn t3_first_party_grant_is_bound_to_its_client_id() {
    let mock = Mock::start().await;
    mock.set_epoch(EPOCH);
    let home = tempfile::tempdir().unwrap();
    drop(
        drive(AuthClient::open_configured(
            first_party(&mock, home.path()),
            Some(EPOCH),
            None,
        ))
        .await
        .unwrap(),
    );
    let mut other = first_party(&mock, home.path());
    other.client_id = LinkClient::FirstParty("port1/systems/zero/oauth-clients/other".into());
    let reopened = drive(AuthClient::open_configured(other, Some(EPOCH), None)).await;
    error(reopened, AuthError::RelinkRequired);
    let mut blank = first_party(&mock, home.path());
    blank.client_id = LinkClient::FirstParty(" ".into());
    error(
        drive(AuthClient::open_configured(blank, Some(EPOCH), None)).await,
        AuthError::Discovery,
    );
}

/// A store that keeps records in memory, as an OS credential vault would.
#[derive(Default, Clone)]
struct Memory(Arc<std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>>);

impl CredentialStore for Memory {
    fn load(&self, name: &str) -> Result<Option<Secret<Vec<u8>>>, AuthError> {
        Ok(self.0.lock().unwrap().get(name).cloned().map(Secret::new))
    }

    fn save(&self, name: &str, bytes: &[u8]) -> Result<(), AuthError> {
        self.0.lock().unwrap().insert(name.into(), bytes.to_vec());
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn t3_a_custom_credential_store_holds_the_grant_instead_of_the_directory() {
    let mock = Mock::start().await;
    mock.set_epoch(EPOCH);
    mock.enable_endpoint_audience().unwrap();
    let home = tempfile::tempdir().unwrap();
    let unused = home.path().join("unused");
    let memory = Memory::default();
    let options = first_party(&mock, &unused);
    let client = drive(AuthClient::open_with_store(
        options,
        Box::new(memory.clone()),
        Some(EPOCH),
        None,
    ))
    .await;
    let client = Arc::new(client.unwrap());
    link(&client).await;
    assert!(!unused.exists());
    let stored = memory.load("grant.json").unwrap().unwrap();
    let record = crate::GrantRecord::read(stored.expose()).unwrap();
    assert!(record.linked);
    assert_eq!(record.client_id, DESKTOP_CLIENT_ID);
    // The same bytes open from a file store too: the record format is one format.
    let files = FileStore::open(home.path()).unwrap();
    files.save("grant.json", stored.expose()).unwrap();
    let reopened = drive(AuthClient::open_configured(
        first_party(&mock, home.path()),
        Some(EPOCH),
        None,
    ))
    .await;
    assert!(reopened.unwrap().has_grant());
}
