//! Selected wire types adapted from the Codex app server's experimental JSON schema.
// OpenAI Codex, Copyright 2025 OpenAI; Apache-2.0 (see NOTICE).
use portos_types::Secret;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

/// Who the client is, as `initialize` tells the app server.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ClientInfo {
    pub name: String,
    pub title: String,
    pub version: String,
}

impl ClientInfo {
    #[must_use]
    pub fn new(name: impl Into<String>, title: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            title: title.into(),
            version: version.into(),
        }
    }
}

/// Minimal initialization always opts into experimental methods.
#[must_use]
pub fn initialize_params(client: &ClientInfo) -> Value {
    serde_json::json!({
        "clientInfo": client,
        "capabilities": {"experimentalApi": true}
    })
}

/// The smallest `thread/start`: an ephemeral thread, optionally in a working
/// directory. [`crate::ThreadSettings`] is the fuller, tool-pinned surface.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadStart<'a> {
    pub ephemeral: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<&'a Path>,
}

impl<'a> ThreadStart<'a> {
    /// An ephemeral thread in the app server's own working directory.
    #[must_use]
    pub const fn ephemeral() -> Self {
        Self {
            ephemeral: true,
            cwd: None,
        }
    }

    /// Start the thread's tools in `cwd`.
    #[must_use]
    pub const fn in_dir(mut self, cwd: &'a Path) -> Self {
        self.cwd = Some(cwd);
        self
    }
}

/// The selected WebRTC-only realtime start surface. The version is always explicit:
/// v3 is GPT-Live with the account's voice; v2 is the Realtime API with a named
/// model, voice and reasoning effort.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeStart<'a> {
    thread_id: &'a str,
    output_modality: &'static str,
    transport: Webrtc<'a>,
    version: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    voice: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'a str>,
    include_startup_context: bool,
    client_managed_handoffs: bool,
    /// Realtime API function tools the client runs itself from its data
    /// channel (v2 only); Codex appends them to the session's tools.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    client_tools: Vec<Value>,
    /// A local image Codex attaches to each hand-off while it is fresh (v2 only).
    #[serde(skip_serializing_if = "Option::is_none")]
    handoff_image_path: Option<&'a str>,
    /// Input audio settings, such as `turn_detection` and `noise_reduction`,
    /// each set over Codex's own (v2 only, patch 0005).
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_input: Option<Value>,
}

#[derive(Serialize)]
struct Webrtc<'a> {
    r#type: &'static str,
    sdp: &'a str,
}

impl<'a> RealtimeStart<'a> {
    #[must_use]
    pub fn new(thread_id: &'a str, sdp: &'a str) -> Self {
        Self {
            thread_id,
            output_modality: "audio",
            transport: Webrtc { r#type: "webrtc", sdp },
            version: "v3",
            model: None,
            voice: None,
            reasoning_effort: None,
            include_startup_context: false,
            client_managed_handoffs: false,
            client_tools: Vec::new(),
            handoff_image_path: None,
            audio_input: None,
        }
    }

    /// A Realtime API (v2) call; patch 0005 creates it on the Platform route.
    #[must_use]
    pub fn realtime(thread_id: &'a str, sdp: &'a str, model: &'a str, voice: &'a str, effort: &'a str) -> Self {
        Self {
            version: "v2",
            model: Some(model),
            voice: Some(voice),
            reasoning_effort: Some(effort),
            ..Self::new(thread_id, sdp)
        }
    }

    /// Function tools, each `{"type":"function","name","description","parameters"}`,
    /// that the client answers on its own data channel; none are sent when empty.
    #[must_use]
    pub fn with_client_tools(mut self, tools: Vec<Value>) -> Self {
        self.client_tools = tools;
        self
    }

    /// The thread the call joins.
    #[must_use]
    pub fn thread_id(&self) -> &'a str {
        self.thread_id
    }

    /// The absolute path of an image each hand-off carries while it is fresh.
    #[must_use]
    pub fn with_handoff_image(mut self, path: Option<&'a str>) -> Self {
        self.handoff_image_path = path;
        self
    }

    /// The session's `audio.input` settings, an object whose keys each replace
    /// Codex's own.
    #[must_use]
    pub fn with_audio_input(mut self, settings: Value) -> Self {
        self.audio_input = Some(settings);
        self
    }
}

/// Parameters used by realtime stop and thread-scoped notifications.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadId {
    pub thread_id: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TurnInterrupt {
    pub thread_id: String,
    pub turn_id: String,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub thread_id: String,
    pub turn_id: String,
    pub call_id: String,
    pub tool: String,
    pub arguments: Value,
    pub namespace: Option<String>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ToolContent {
    InputText {
        text: String,
    },
    InputImage {
        #[serde(rename = "imageUrl")]
        image_url: String,
    },
    InputAudio {
        #[serde(rename = "audioUrl")]
        audio_url: String,
    },
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ToolResult {
    pub content_items: Vec<ToolContent>,
    pub success: bool,
}

/// Only the two sign-in modes consumed by the bridge are projected.
/// Secret bytes are exposed solely to the bounded wire serializer.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum LoginParams<'a> {
    ApiKey {
        #[serde(rename = "apiKey", serialize_with = "serialize_secret")]
        api_key: &'a Secret<String>,
    },
    ChatgptDeviceCode {},
}

fn serialize_secret<S: serde::Serializer>(value: &Secret<String>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(value.expose())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRead {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<bool>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum LoginResult {
    ApiKey,
    ChatgptDeviceCode {
        #[serde(rename = "loginId")]
        login_id: String,
        #[serde(rename = "verificationUrl")]
        verification_url: String,
        #[serde(rename = "userCode")]
        user_code: Secret<String>,
    },
}

/// Selected account fields; routing/plan metadata stays available in the raw reply.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountReadResult {
    pub account: Option<Account>,
    pub requires_openai_auth: bool,
    pub workspace_routing: Option<Value>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Account {
    ApiKey,
    Chatgpt {
        email: Option<String>,
        #[serde(rename = "planType")]
        plan_type: String,
    },
}

/// Project the thread identifier needed for subsequent operations, and the
/// effective service tier when the app server reports one.
#[derive(Deserialize)]
pub struct ThreadStartResult {
    pub thread: Thread,
    /// The tier the server applied; an unsupported request is served as `default`.
    #[serde(default, rename = "serviceTier")]
    pub service_tier: Option<String>,
}

#[derive(Deserialize)]
pub struct Thread {
    pub id: String,
}

/// Known notifications are optional projections of a preserved raw envelope.
/// A future method remains an ordinary raw `Message::Notification`.
#[derive(Deserialize)]
#[serde(tag = "method", content = "params")]
pub enum KnownNotification {
    #[serde(rename = "thread/realtime/started")]
    Started(RealtimeStarted),
    #[serde(rename = "thread/realtime/sdp")]
    Sdp(RealtimeSdp),
    #[serde(rename = "thread/realtime/itemAdded")]
    ItemAdded(RealtimeItem),
    #[serde(rename = "thread/realtime/transcript/delta")]
    TranscriptDelta(TranscriptDelta),
    #[serde(rename = "thread/realtime/transcript/done")]
    TranscriptDone(TranscriptDone),
    #[serde(rename = "thread/realtime/error")]
    Error(RealtimeError),
    #[serde(rename = "thread/realtime/closed")]
    Closed(RealtimeClosed),
    #[serde(rename = "account/login/completed")]
    LoginCompleted(LoginCompleted),
    #[serde(rename = "account/updated")]
    AccountUpdated(AccountUpdated),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeStarted {
    pub thread_id: String,
    pub version: String,
    pub realtime_session_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeSdp {
    pub thread_id: String,
    pub sdp: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeItem {
    pub thread_id: String,
    pub item: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptDelta {
    pub thread_id: String,
    pub role: String,
    pub delta: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptDone {
    pub thread_id: String,
    pub role: String,
    pub text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeError {
    pub thread_id: String,
    pub message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeClosed {
    pub thread_id: String,
    pub reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginCompleted {
    pub login_id: Option<String>,
    pub success: bool,
    pub error: Option<String>,
    pub onboarding_entrypoint: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountUpdated {
    pub auth_mode: Option<String>,
    pub plan_type: Option<String>,
}
