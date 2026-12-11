//! A tiny scripted Codex app server for tests. It speaks the Codex dialect
//! over any byte stream and answers only the calls this crate makes:
//!
//! - every request before `initialize` is refused with -32002;
//! - `account/read` reports a `ChatGPT` account unless signed out;
//! - `account/login/start` returns a fixed device code, then signs in and sends
//!   `account/login/completed`;
//! - `turn/start` answers `You said: <text>` as deltas and a completed item; a
//!   turn whose text is `fail` fails, and one starting `deltas:` sends no item;
//!   `ask` first sends the request [`ASK_ID`] and finishes once it is answered,
//!   with the answer's error code in its text; `hang` runs until
//!   `turn/interrupt`;
//! - `thread/realtime/start` answers the SDP `v=0 fake-answer` and one
//!   transcript line, a realtime error for the offer `refuse`, or nothing for
//!   the offer `silent`;
//! - `thread/realtime/stop` closes the call.
//!
//! Every notification carries a deterministic `emittedAtMs`, and each turn
//! first streams a delta for another thread, which clients must ignore.
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

/// The device code the fake hands out.
pub const DEVICE_URL: &str = "https://auth.example.test/device";
pub const DEVICE_CODE: &str = "FAKE-CODE";
/// The SDP answer to every accepted offer.
pub const SDP_ANSWER: &str = "v=0 fake-answer";

/// The fake's state for one connection.
#[derive(Clone, Debug, Default)]
pub struct FakeAppServer {
    signed_in: bool,
    initialized: bool,
    threads: u32,
    turns: u32,
    emitted: i64,
    waiting: Option<Waiting>,
}

impl FakeAppServer {
    /// A fake with a signed-in `ChatGPT` account.
    #[must_use]
    pub fn new() -> Self {
        Self {
            signed_in: true,
            ..Self::default()
        }
    }

    /// A fake with no account, for the device-code sign-in.
    #[must_use]
    pub fn signed_out() -> Self {
        Self::default()
    }

    /// Serve one connection until the reader ends.
    ///
    /// # Errors
    /// Reading or writing failed, or a line was not JSON.
    pub async fn serve<R, W>(mut self, reader: R, mut writer: W) -> std::io::Result<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let mut lines = BufReader::new(reader).lines();
        while let Some(line) = lines.next_line().await? {
            let message: Value = serde_json::from_str(&line).map_err(std::io::Error::other)?;
            for reply in self.handle(&message) {
                let mut bytes = serde_json::to_vec(&reply).map_err(std::io::Error::other)?;
                bytes.push(b'\n');
                writer.write_all(&bytes).await?;
            }
            writer.flush().await?;
        }
        Ok(())
    }

    /// The envelopes the fake sends for one inbound envelope, in order.
    pub fn handle(&mut self, message: &Value) -> Vec<Value> {
        let Some(id) = message.get("id").cloned() else {
            return Vec::new();
        };
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            let notes = self.answered(message);
            return notes.into_iter().map(|note| self.stamp(note)).collect();
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        if method == "initialize" {
            self.initialized = true;
            return vec![json!({"id": id, "result": {"userAgent": "fake-codex"}})];
        }
        if !self.initialized {
            return vec![failure(&id, -32002, "Not initialized")];
        }
        let (result, notes) = match method {
            "account/read" => (self.account(), Vec::new()),
            "account/login/start" => self.login(&params),
            "thread/start" => {
                self.threads += 1;
                (
                    json!({"thread": {"id": format!("thread-{}", self.threads)}}),
                    Vec::new(),
                )
            }
            "turn/start" => self.turn(&params),
            "turn/interrupt" => (json!({}), self.interrupt(&params)),
            "thread/realtime/start" => (json!({}), call(&params)),
            "thread/realtime/stop" => {
                let thread = params.get("threadId").cloned().unwrap_or(Value::Null);
                let closed = note(
                    "thread/realtime/closed",
                    json!({"threadId": thread, "reason": "requested"}),
                );
                (json!({}), vec![closed])
            }
            _ => return vec![failure(&id, -32601, "Method not found")],
        };
        let mut out = vec![json!({"id": id, "result": result})];
        out.extend(notes.into_iter().map(|note| self.stamp(note)));
        out
    }

    fn stamp(&mut self, mut note: Value) -> Value {
        if note.get("id").is_some() {
            return note;
        }
        self.emitted += 1;
        note["emittedAtMs"] = json!(1_000 + self.emitted);
        note
    }

    fn account(&self) -> Value {
        let account = if self.signed_in {
            json!({"type": "chatgpt", "email": null, "planType": "plus"})
        } else {
            Value::Null
        };
        json!({"account": account, "requiresOpenaiAuth": true})
    }

    fn login(&mut self, params: &Value) -> (Value, Vec<Value>) {
        if params.get("type").and_then(Value::as_str) != Some("chatgptDeviceCode") {
            return (json!({"type": "apiKey"}), Vec::new());
        }
        self.signed_in = true;
        let result = json!({"type": "chatgptDeviceCode", "loginId": "fake-login",
            "verificationUrl": DEVICE_URL, "userCode": DEVICE_CODE});
        let done = note(
            "account/login/completed",
            json!({"loginId": "fake-login", "success": true, "error": null}),
        );
        (result, vec![done])
    }

    fn turn(&mut self, params: &Value) -> (Value, Vec<Value>) {
        self.turns += 1;
        let turn = format!("turn-{}", self.turns);
        let thread = params.get("threadId").cloned().unwrap_or(Value::Null);
        let text = params
            .pointer("/input/0/text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let ids = json!({"threadId": thread, "turnId": turn, "itemId": "item-1"});
        let delta = |delta: &str| {
            let mut params = ids.clone();
            params["delta"] = delta.into();
            note("item/agentMessage/delta", params)
        };
        let mut notes = vec![
            note(
                "item/agentMessage/delta",
                json!({"threadId": "other", "turnId": "x", "delta": "noise"}),
            ),
            note(
                "turn/started",
                json!({"threadId": thread, "turn": {"id": turn, "status": "inProgress"}}),
            ),
            delta("You said: "),
            delta(&text),
        ];
        let reply = json!({"turn": {"id": turn, "status": "inProgress", "items": []}});
        match text.as_str() {
            "hang" => self.waiting = Some(Waiting::Interrupt { thread, turn }),
            "ask" => {
                let call = json!({"threadId": thread, "turnId": turn, "callId": "call-1",
                    "tool": "lookup", "arguments": {}});
                notes.push(json!({"id": ASK_ID, "method": "item/tool/call", "params": call}));
                self.waiting = Some(Waiting::Answer { thread, turn });
            }
            _ => notes.extend(finish(&thread, &turn, &text)),
        }
        (reply, notes)
    }

    fn answered(&mut self, message: &Value) -> Vec<Value> {
        let Some(Waiting::Answer { thread, turn }) = self.waiting.take() else {
            return Vec::new();
        };
        let outcome = match message.pointer("/error/code").and_then(Value::as_i64) {
            Some(code) => format!("ask (refused {code})"),
            None => "ask (answered)".to_owned(),
        };
        finish(&thread, &turn, &outcome)
    }

    fn interrupt(&mut self, params: &Value) -> Vec<Value> {
        let Some(Waiting::Interrupt { thread, turn }) = self.waiting.take() else {
            return Vec::new();
        };
        if params.get("turnId").and_then(Value::as_str) != Some(turn.as_str()) {
            return Vec::new();
        }
        let finished = json!({"id": turn, "status": "interrupted", "error": null});
        vec![note("turn/completed", json!({"threadId": thread, "turn": finished}))]
    }
}

/// The id of the request an `ask` turn sends.
pub const ASK_ID: &str = "fake-ask";

/// A turn the fake holds open.
#[derive(Clone, Debug)]
enum Waiting {
    /// Until `turn/interrupt`.
    Interrupt { thread: Value, turn: String },
    /// Until the client answers [`ASK_ID`].
    Answer { thread: Value, turn: String },
}

fn finish(thread: &Value, turn: &str, text: &str) -> Vec<Value> {
    let mut notes = Vec::new();
    if !text.starts_with("deltas:") {
        let item = json!({"type": "agentMessage", "id": "item-1", "text": format!("You said: {text}")});
        notes.push(note(
            "item/completed",
            json!({"threadId": thread, "turnId": turn, "item": item}),
        ));
    }
    let finished = if text == "fail" {
        json!({"id": turn, "status": "failed", "error": {"message": "synthetic failure"}})
    } else {
        json!({"id": turn, "status": "completed", "error": null})
    };
    notes.push(note("turn/completed", json!({"threadId": thread, "turn": finished})));
    notes
}

fn call(params: &Value) -> Vec<Value> {
    let thread = params.get("threadId").cloned().unwrap_or(Value::Null);
    let offer = params.pointer("/transport/sdp").and_then(Value::as_str);
    if offer == Some("silent") {
        return Vec::new();
    }
    if offer == Some("refuse") {
        return vec![note(
            "thread/realtime/error",
            json!({"threadId": thread, "message": "synthetic refusal"}),
        )];
    }
    let version = params.get("version").cloned().unwrap_or(Value::Null);
    vec![
        note(
            "thread/realtime/started",
            json!({"threadId": thread, "version": version, "realtimeSessionId": null}),
        ),
        note("thread/realtime/sdp", json!({"threadId": thread, "sdp": SDP_ANSWER})),
        note(
            "thread/realtime/transcript/done",
            json!({"threadId": thread, "role": "assistant", "text": "hello"}),
        ),
    ]
}

fn note(method: &str, params: Value) -> Value {
    let mut note = json!({"method": method});
    note["params"] = params;
    note
}

fn failure(id: &Value, code: i64, message: &str) -> Value {
    json!({"id": id, "error": {"code": code, "message": message}})
}
