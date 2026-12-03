//! Envelope dialects. Each is a zero-sized marker used as a type parameter.

/// How envelopes mark their protocol, and which remote errors are transient.
pub trait Dialect: Send + Sync + 'static {
    /// The `jsonrpc` member: every inbound envelope must carry exactly this
    /// value and every outbound one sends it. `None` refuses the member on
    /// input and omits it on output.
    const VERSION: Option<&'static str>;

    /// Whether a remote error is worth retrying. Only the code and message are
    /// consulted, and neither is retained.
    #[must_use]
    fn transient(code: i64, message: &str) -> bool {
        let _ = (code, message);
        false
    }
}

/// Strict JSON-RPC 2.0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JsonRpc2;

impl Dialect for JsonRpc2 {
    const VERSION: Option<&'static str> = Some("2.0");
}

/// The Codex app server's dialect: JSON-RPC 2.0 envelopes without the
/// `jsonrpc` member, which is refused when present.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Codex;

impl Dialect for Codex {
    const VERSION: Option<&'static str> = None;

    // OpenAI Codex rust-v0.160.0's fixed transport categories (Apache-2.0; see
    // NOTICE); no raw text or data is retained.
    fn transient(code: i64, message: &str) -> bool {
        code == -32603
            && matches!(
                message,
                "workspace routing discovery failed" | "workspace routing discovery timed out"
            )
    }
}
