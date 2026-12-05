//! Test helpers: a linked owner against the shared loopback Port OS.
use portos_auth::{AuthClient, AuthOptions, LinkClient, LinkInstructions, mock, mock::Mock};
use serde_json::json;
use std::{future::Future, path::Path, sync::Arc, task::Poll, time::Duration};
use tokio::time::advance;

/// The endpoint scopes plus one read scope the bridge's MCP tools use.
pub(super) const SCOPES: [&str; 4] = ["group:read", "message:send", "endpoint:write", "endpoint:read"];
pub(super) const EPOCH: u64 = 1_800_000_000;
const REGISTER: &str = "/custom/register";

/// Poll to completion, keeping fake time manual while the runtime delivers
/// socket readiness and runs the mock.
pub(crate) async fn drive<F: Future>(future: F) -> F::Output {
    tokio::pin!(future);
    std::future::poll_fn(|cx| match future.as_mut().poll(cx) {
        Poll::Ready(value) => Poll::Ready(value),
        Poll::Pending => {
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await
}

/// A registered (DCR) owner approved for the REST base and `/mcp` together.
pub(super) async fn linked(mock: &Mock, directory: &Path, scopes: &[&str]) -> Arc<AuthClient> {
    let mut metadata = mock::metadata(&mock.base);
    metadata["registration_endpoint"] = json!(format!("{}{REGISTER}", mock.base));
    mock.state.lock().unwrap().metadata = Some(metadata);
    mock.fault(REGISTER, 201, json!({"client_id":"dcr_synthetic"}));
    let options = AuthOptions {
        resource_url: format!("{}/mcp", mock.base),
        client_id: LinkClient::Automatic {
            name: "Test Echo".into(),
        },
        scopes: scopes.iter().map(|scope| (*scope).into()).collect(),
        storage_dir: directory.into(),
        request_timeout: Duration::from_secs(2),
    };
    let owner = Arc::new(
        drive(AuthClient::open_configured(options, Some(EPOCH), None))
            .await
            .unwrap(),
    );
    let link = drive(owner.begin_link()).await.unwrap();
    let task = start_approval(owner.clone(), link).await;
    advance(Duration::from_secs(5)).await;
    drive(task).await.unwrap().unwrap();
    assert!(owner.has_grant());
    owner
}

// Acknowledge the first poll only after await_approval registers its sleep.
async fn start_approval(
    client: Arc<AuthClient>,
    link: LinkInstructions,
) -> tokio::task::JoinHandle<Result<(), portos_auth::AuthError>> {
    let (ready, registered) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let mut ready = Some(ready);
        let future = client.await_approval(link);
        tokio::pin!(future);
        std::future::poll_fn(|cx| {
            let result = future.as_mut().poll(cx);
            if let Some(ready) = ready.take() {
                ready.send(()).unwrap();
            }
            result
        })
        .await
    });
    drive(registered).await.unwrap();
    task
}
