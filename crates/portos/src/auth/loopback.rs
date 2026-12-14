//! A loopback redirect for desktop and command-line sign-in (RFC 8252 section 7.3).
use crate::Error;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

/// What the authorization server sent to the redirect URI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Callback {
    pub code: String,
    pub state: String,
}

/// Listens on `127.0.0.1` for the one redirect of an authorization code flow.
pub struct LoopbackRedirect {
    listener: TcpListener,
    port: u16,
}

const PAGE: &str = "<!doctype html><title>Port OS</title><p>Signed in. You can close this window.</p>";

impl LoopbackRedirect {
    /// Binds `127.0.0.1:port`; port 0 picks a free one (the redirect URI must be registered
    /// for the client, so use the port it names when it names one).
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when the port cannot be bound.
    pub async fn bind(port: u16) -> Result<Self, Error> {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .await
            .map_err(|error| Error::Config(format!("cannot listen on 127.0.0.1:{port}: {error}")))?;
        let port = listener
            .local_addr()
            .map_err(|error| Error::Config(error.to_string()))?
            .port();
        Ok(Self { listener, port })
    }

    /// `http://127.0.0.1:<port>/callback`, the redirect URI to put in the authorization request.
    #[must_use]
    pub fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}/callback", self.port)
    }

    /// Waits for the redirect and returns its code and state. Requests to other paths are
    /// answered 404 and ignored.
    ///
    /// # Errors
    ///
    /// [`Error::Auth`] when the redirect carries an OAuth `error` or no code.
    pub async fn wait(&self) -> Result<Callback, Error> {
        loop {
            let (mut stream, _) = self
                .listener
                .accept()
                .await
                .map_err(|error| Error::Auth(format!("loopback accept failed: {error}")))?;
            let mut buffer = vec![0_u8; 8192];
            let read = stream.read(&mut buffer).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&buffer[..read]);
            let target = head.split_whitespace().nth(1).unwrap_or_default().to_owned();
            let Some(query) = target.strip_prefix("/callback") else {
                let _ = stream
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                continue;
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
                PAGE.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
            return parse(query.trim_start_matches('?'));
        }
    }
}

fn parse(query: &str) -> Result<Callback, Error> {
    let mut code = None;
    let mut state = String::new();
    let mut error = None;
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match name.as_ref() {
            "code" => code = Some(value.into_owned()),
            "state" => state = value.into_owned(),
            "error" => error = Some(value.into_owned()),
            _ => {}
        }
    }
    match (error, code) {
        (Some(error), _) => Err(Error::Auth(format!("authorization failed: {error}"))),
        (None, Some(code)) => Ok(Callback { code, state }),
        (None, None) => Err(Error::Auth("the redirect has no code".to_owned())),
    }
}
