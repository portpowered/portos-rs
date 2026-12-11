//! Connections (user MCP servers) rendered into the app server's own config:
//! one `config/batchWrite` that replaces `mcp_servers` whole and keeps MCP
//! OAuth tokens in `CODEX_HOME/.credentials.json`. echo-codex holds no config
//! types; the bridge maps its resolved connections to [`McpServerEntry`] and
//! its `ChatGPT` connector settings to [`AppEntry`] (`apps.<id>`).
// Key names follow the generated schema of the pinned app server (`ConfigEdit`,
// `RawMcpServerConfig`, `McpServerOAuthConfig`).
// OpenAI Codex, Copyright 2025 OpenAI; Apache-2.0 (see NOTICE).
use serde_json::{Map, Value, json};

/// One streamable-HTTP MCP server as the app server's `mcp_servers.<name>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerEntry {
    pub name: String,
    pub url: String,
    /// A pre-registered OAuth client; `None` lets Codex register one (DCR).
    pub client_id: Option<String>,
    pub scopes: Vec<String>,
    pub enabled_tools: Option<Vec<String>>,
    /// `default_tools_approval_mode`: `"approve"`, or `"writes"` for read-only.
    pub approval_mode: &'static str,
}

impl McpServerEntry {
    fn table(&self) -> Value {
        let mut table = json!({"url": self.url, "default_tools_approval_mode": self.approval_mode});
        if !self.scopes.is_empty() {
            table["scopes"] = json!(self.scopes);
        }
        if let Some(tools) = &self.enabled_tools {
            table["enabled_tools"] = json!(tools);
        }
        if let Some(client_id) = &self.client_id {
            table["oauth"] = json!({"client_id": client_id});
        }
        table
    }
}

/// One `ChatGPT` connector's Echo-side settings as `apps.<id>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEntry {
    pub id: String,
    pub enabled: bool,
    /// `default_tools_approval_mode`, as for [`McpServerEntry`].
    pub approval_mode: &'static str,
}

/// `config/batchWrite` params: `mcp_servers` replaced whole, the file token
/// store and Codex's own callback port, and the phone-facing callback URL only
/// when one is given (a pending connect). `apps` is replaced whole when given
/// (`ChatGPT` sign-in only); the launch's `apps._default` sits in a higher
/// layer and survives.
#[must_use]
pub fn batch_write_params(
    servers: &[McpServerEntry],
    apps: Option<&[AppEntry]>,
    callback_url: Option<&str>,
    callback_port: u16,
) -> Value {
    let table: Map<String, Value> = servers
        .iter()
        .map(|server| (server.name.clone(), server.table()))
        .collect();
    let mut edits = vec![
        replace("mcp_servers", Value::Object(table)),
        replace("mcp_oauth_credentials_store", "file".into()),
        replace("mcp_oauth_callback_port", callback_port.into()),
    ];
    if let Some(url) = callback_url {
        edits.push(replace("mcp_oauth_callback_url", url.into()));
    }
    if let Some(apps) = apps {
        let table: Map<String, Value> = apps
            .iter()
            .map(|app| {
                let settings = json!({"enabled": app.enabled, "default_tools_approval_mode": app.approval_mode});
                (app.id.clone(), settings)
            })
            .collect();
        edits.push(replace("apps", Value::Object(table)));
    }
    json!({"edits": edits})
}

fn replace(key: &str, value: Value) -> Value {
    let mut edit = json!({"keyPath": key, "mergeStrategy": "replace"});
    edit["value"] = value;
    edit
}

/// The code-mode namespace of a connection's tools (plan Task 1: `mcp__spoof`).
#[must_use]
pub fn connection_namespace(name: &str) -> String {
    format!("mcp__{name}")
}

/// The code-mode namespace of a `ChatGPT` connector's tools, from the name
/// they carry (`app/installed`'s `runtimeName`): Codex's `codex_apps__` +
/// `sanitize_name`, then its Responses-API sanitizing under `mcp__`. Codex adds
/// a hash only when two connectors collide; such a pair is left undeclared.
#[must_use]
pub fn app_namespace(runtime_name: &str) -> String {
    let slug: String = runtime_name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "app" } else { slug };
    format!("mcp__codex_apps__{}", slug.replace('-', "_"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTION: &str = "https://mcp.notion.com/mcp"; // lint-rules: allow-literal catalog URL fixture, never contacted
    const DOCS: &str = "https://mcp.example.test/mcp"; // lint-rules: allow-literal synthetic connection fixture, never contacted

    fn notion() -> McpServerEntry {
        McpServerEntry {
            name: "notion".into(),
            url: NOTION.into(),
            client_id: None,
            scopes: Vec::new(),
            enabled_tools: None,
            approval_mode: "approve",
        }
    }

    fn value<'a>(params: &'a Value, key: &str) -> Option<&'a Value> {
        let edits = params["edits"].as_array()?;
        let edit = edits.iter().find(|edit| edit["keyPath"] == key)?;
        assert_eq!(edit["mergeStrategy"], "replace");
        Some(&edit["value"])
    }

    #[test]
    fn batch_write_replaces_servers_and_sets_file_store() {
        let params = batch_write_params(&[notion()], None, None, 8766);
        assert_eq!(params["edits"].as_array().map(Vec::len), Some(3));
        let servers = value(&params, "mcp_servers").unwrap();
        assert_eq!(
            servers,
            &json!({"notion": {"url": NOTION, "default_tools_approval_mode": "approve"}})
        );
        assert_eq!(servers["notion"].get("oauth"), None);
        assert_eq!(value(&params, "mcp_oauth_credentials_store"), Some(&json!("file")));
        assert_eq!(value(&params, "mcp_oauth_callback_port"), Some(&json!(8766)));
        assert_eq!(value(&params, "mcp_oauth_callback_url"), None);
    }

    #[test]
    fn batch_write_carries_client_scopes_tools_and_callback_url() {
        let docs = McpServerEntry {
            name: "docs".into(),
            url: DOCS.into(),
            client_id: Some("synthetic-client".into()),
            scopes: vec!["read".into()],
            enabled_tools: Some(vec!["search".into()]),
            approval_mode: "writes",
        };
        let url = "https://127.0.0.1:8765/callback";
        let params = batch_write_params(&[notion(), docs], None, Some(url), 18766);
        assert_eq!(
            value(&params, "mcp_servers").unwrap()["docs"],
            json!({"url": DOCS, "default_tools_approval_mode": "writes",
                "scopes": ["read"], "enabled_tools": ["search"], "oauth": {"client_id": "synthetic-client"}})
        );
        assert_eq!(value(&params, "mcp_oauth_callback_port"), Some(&json!(18766)));
        assert_eq!(value(&params, "mcp_oauth_callback_url"), Some(&json!(url)));
    }

    #[test]
    fn batch_write_empty_list_clears_servers() {
        let params = batch_write_params(&[], None, None, 8766);
        assert_eq!(value(&params, "mcp_servers"), Some(&json!({})));
    }

    #[test]
    fn batch_write_replaces_apps_only_when_given() {
        let gmail = AppEntry {
            id: "connector_gmail".into(),
            enabled: false,
            approval_mode: "writes",
        };
        let params = batch_write_params(&[], Some(&[gmail]), None, 8766);
        assert_eq!(params["edits"].as_array().map(Vec::len), Some(4));
        assert_eq!(
            value(&params, "apps"),
            Some(&json!({"connector_gmail": {"enabled": false, "default_tools_approval_mode": "writes"}}))
        );
        assert_eq!(
            value(&batch_write_params(&[], Some(&[]), None, 8766), "apps"),
            Some(&json!({}))
        );
        assert_eq!(value(&batch_write_params(&[], None, None, 8766), "apps"), None);
    }

    #[test]
    fn namespaces_match_codex_sanitizing() {
        assert_eq!(app_namespace("Gmail"), "mcp__codex_apps__gmail");
        assert_eq!(app_namespace("Google Drive"), "mcp__codex_apps__google_drive");
        assert_eq!(app_namespace("Spoof Mail"), "mcp__codex_apps__spoof_mail");
        assert_eq!(app_namespace(" Notion! "), "mcp__codex_apps__notion");
        assert_eq!(app_namespace("A & B"), "mcp__codex_apps__a___b");
        assert_eq!(app_namespace("Caf\u{e9}"), "mcp__codex_apps__caf");
        assert_eq!(app_namespace("!!"), "mcp__codex_apps__app");
    }

    #[test]
    fn connection_namespace_is_the_server_name_under_mcp() {
        assert_eq!(connection_namespace("notion"), "mcp__notion");
    }
}
