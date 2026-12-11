//! Settings for an isolated, client-tool-only Codex app-server thread.
use portos_jsonrpc::{Codex, Error, RpcIo};
use serde::Serialize;
use serde_json::{Value, json};

/// A bridge-owned tool. Its arguments and result remain owned by its caller.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DynamicTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// The minimal thread/start surface, adapted from the pinned generated schema.
// OpenAI Codex, Copyright 2025 OpenAI; Apache-2.0 (see NOTICE).
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSettings {
    ephemeral: bool,
    approval_policy: &'static str,
    sandbox: &'static str,
    environments: Vec<Value>,
    dynamic_tools: Vec<DynamicTool>,
    config: Value,
    /// Connection names whose namespaces follow the search ones.
    #[serde(skip)]
    connections: Vec<String>,
    /// `ChatGPT` connector runtime names whose namespaces follow.
    #[serde(skip)]
    apps: Vec<String>,
}

impl ThreadSettings {
    /// Disable the tools that need the exec role or the screen, keep Codex's
    /// other defaults (subagents, goals, asking the user) and preserve exactly
    /// the caller's tools.
    #[must_use]
    pub fn new(dynamic_tools: Vec<DynamicTool>) -> Self {
        Self {
            ephemeral: true,
            approval_policy: "never",
            sandbox: "read-only",
            environments: Vec::new(),
            dynamic_tools,
            config: json!({
                "features.view_image": false,
                "features.shell_tool": false,
                "features.unified_exec": false,
                "tools.update_plan.enabled": false,
                // Every catalog model is code-mode-only. `functions` is the pin's
                // namespace for the caller's tools and `web` holds `web.run`, the
                // only search path for these models: declared directly they need no
                // code-mode host, which an embedded install may not have. The
                // embedded source leaves `literature_search_query` out of a direct
                // `web.run`, which gpt-6.2-* would otherwise refuse (HTTP 400).
                "features.code_mode.direct_only_tool_namespaces": DIRECT_WITH_SEARCH,
                "web_search": "live",
                "skills.include_instructions": false,
            }),
            connections: Vec::new(),
            apps: Vec::new(),
        }
    }
    /// Adapt the caller's validated bridge mode without a config-crate dependency.
    /// Disabled search also leaves `web` out of the direct namespaces.
    #[must_use]
    pub fn with_web_search(mut self, mode: &str) -> Self {
        self.config["web_search"] = mode.into();
        self.direct()
    }

    /// Declare each connection's namespace direct, after `web`/`functions`. A
    /// namespace with no server yet costs nothing, so a connection made during
    /// the call needs only a reload. Composes with `with_web_search` either way.
    #[must_use]
    pub fn with_connections(mut self, names: &[String]) -> Self {
        self.connections = names.to_vec();
        self.direct()
    }

    /// Declare `ChatGPT` connectors' namespaces direct (by runtime name), after
    /// the connections'. Like those, one with no tools yet costs nothing.
    #[must_use]
    pub fn with_apps(mut self, runtime_names: &[String]) -> Self {
        self.apps = runtime_names.to_vec();
        self.direct()
    }

    fn direct(mut self) -> Self {
        let mode = self.config["web_search"].as_str().unwrap_or_default();
        let mut direct: Vec<String> = direct_namespaces(mode).into_iter().map(str::to_owned).collect();
        let namespaces = self
            .connections
            .iter()
            .map(|name| crate::connections::connection_namespace(name))
            .chain(self.apps.iter().map(|name| crate::connections::app_namespace(name)));
        for namespace in namespaces {
            if !direct.contains(&namespace) {
                direct.push(namespace);
            }
        }
        self.config["features.code_mode.direct_only_tool_namespaces"] = direct.into();
        self
    }

    /// With a workspace, select the exec environment registered as
    /// `environment_id` and turn on Codex's shell, file and image tools, which
    /// run there: `view_image` reads through the environment, so never as the
    /// client's own user.
    #[must_use]
    pub fn with_exec_environment(mut self, environment_id: &str, cwd: Option<&str>) -> Self {
        let Some(cwd) = cwd else {
            return self;
        };
        self.environments = vec![json!({"environmentId": environment_id, "cwd": cwd})];
        self.config["features.shell_tool"] = true.into();
        self.config["features.unified_exec"] = true.into();
        self.config["features.view_image"] = true.into();
        self
    }

    /// Codex's own default for every tool switch this crate sets, keeping only
    /// the search mode and its direct namespaces: the reference a parity check
    /// compares a client's own declarations with.
    #[must_use]
    pub fn with_codex_defaults(mut self) -> Self {
        const KEEP: [&str; 2] = ["web_search", "features.code_mode.direct_only_tool_namespaces"];
        if let Some(config) = self.config.as_object_mut() {
            config.retain(|key, _| KEEP.contains(&key.as_str()));
        }
        self
    }
}

/// Put a thread on the exec environment under the external sandbox policy
/// before its first turn.
///
/// # Errors
/// Returns the app server's refusal or a transport failure.
pub async fn use_external_sandbox<R, W>(io: &mut RpcIo<R, W, Codex>, thread: &str) -> Result<(), Error>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let params = json!({"threadId": thread, "sandboxPolicy": external_sandbox_policy()});
    let request = io.begin_request("thread/settings/update", &params)?;
    io.wait_reply(&request).await.map(drop)
}

/// The sandbox policy a thread with the exec environment runs under: the
/// environment's own user and resource limits contain the tools, not Codex's
/// sandbox. The tools get internet.
#[must_use]
pub fn external_sandbox_policy() -> Value {
    json!({"type": "externalSandbox", "networkAccess": "enabled"})
}

const DIRECT_WITH_SEARCH: [&str; 2] = ["web", "functions"];
const DIRECT_WITHOUT_SEARCH: [&str; 1] = ["functions"];

/// The code-mode namespaces declared directly for a web-search mode.
#[must_use]
pub fn direct_namespaces(mode: &str) -> Vec<&'static str> {
    if mode == "disabled" {
        DIRECT_WITHOUT_SEARCH.to_vec()
    } else {
        DIRECT_WITH_SEARCH.to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXEC: &str = "exec";

    #[test]
    fn web_search_changes_only_the_mode_and_its_direct_namespaces() {
        for mode in ["live", "cached", "disabled"] {
            let tool = DynamicTool {
                name: "test_echo".into(),
                description: "Echo".into(),
                input_schema: json!({"type":"object"}),
            };
            for tools in [vec![], vec![tool]] {
                let mut expected = serde_json::to_value(ThreadSettings::new(tools.clone())).unwrap();
                expected["config"]["web_search"] = mode.into();
                let direct = if mode == "disabled" {
                    json!(["functions"])
                } else {
                    json!(["web", "functions"])
                };
                expected["config"]["features.code_mode.direct_only_tool_namespaces"] = direct;
                assert_eq!(
                    serde_json::to_value(ThreadSettings::new(tools).with_web_search(mode)).unwrap(),
                    expected
                );
            }
        }
    }

    #[test]
    fn thread_settings_preserve_empty_and_nonempty_caller_tools() -> Result<(), serde_json::Error> {
        let empty = serde_json::to_value(ThreadSettings::new(vec![]))?;
        assert_eq!(empty["dynamicTools"], json!([]));
        assert_eq!(empty["ephemeral"], true);
        assert_eq!(empty["approvalPolicy"], "never");
        assert_eq!(empty["sandbox"], "read-only");
        assert_eq!(empty["environments"], json!([]));
        assert_eq!(empty["config"].get("mcp_servers"), None);
        assert_eq!(empty["config"]["features.shell_tool"], false);
        assert_eq!(empty["config"]["features.unified_exec"], false);
        assert_eq!(
            empty["config"],
            json!({
                "features.view_image": false,
                "features.shell_tool": false,
                "features.unified_exec": false,
                "tools.update_plan.enabled": false,
                "features.code_mode.direct_only_tool_namespaces": ["web", "functions"],
                "web_search": "live",
                "skills.include_instructions": false,
            })
        );
        let tool = DynamicTool {
            name: "echo_test".into(),
            description: "Synthetic echo".into(),
            input_schema: json!({"type": "object"}),
        };
        let configured = serde_json::to_value(ThreadSettings::new(vec![tool.clone()]))?;
        assert_eq!(configured["dynamicTools"], json!([tool]));
        Ok(())
    }

    #[test]
    fn thread_settings_have_no_mcp_servers_pin() -> Result<(), serde_json::Error> {
        let settings = ThreadSettings::new(vec![]).with_connections(&["notion".into()]);
        let config = &serde_json::to_value(settings)?["config"];
        assert_eq!(config.get("mcp_servers"), None);
        assert_eq!(config.get("connections"), None);
        Ok(())
    }

    #[test]
    fn connections_extend_direct_namespaces() -> Result<(), serde_json::Error> {
        let names = ["notion".to_owned()];
        let namespaces = |settings: ThreadSettings| -> Result<Value, serde_json::Error> {
            Ok(serde_json::to_value(settings)?["config"]["features.code_mode.direct_only_tool_namespaces"].clone())
        };
        let after = ThreadSettings::new(vec![])
            .with_web_search("disabled")
            .with_connections(&names);
        let before = ThreadSettings::new(vec![])
            .with_connections(&names)
            .with_web_search("disabled");
        assert_eq!(namespaces(after)?, json!(["functions", "mcp__notion"]));
        assert_eq!(namespaces(before)?, json!(["functions", "mcp__notion"]));
        let live = ThreadSettings::new(vec![]).with_connections(&["notion".into(), "docs".into()]);
        assert_eq!(
            namespaces(live)?,
            json!(["web", "functions", "mcp__notion", "mcp__docs"])
        );
        assert_eq!(
            namespaces(ThreadSettings::new(vec![]).with_connections(&[]))?,
            json!(["web", "functions"])
        );
        let apps = ThreadSettings::new(vec![])
            .with_apps(&["Gmail".into(), "Google Drive".into(), "gmail".into()])
            .with_connections(&names);
        assert_eq!(
            namespaces(apps)?,
            json!([
                "web",
                "functions",
                "mcp__notion",
                "mcp__codex_apps__gmail",
                "mcp__codex_apps__google_drive"
            ])
        );
        Ok(())
    }

    #[test]
    fn exec_environment_selects_one_environment_and_only_the_exec_tool_switches() -> Result<(), serde_json::Error> {
        let plain = serde_json::to_value(ThreadSettings::new(vec![]))?;
        let off = serde_json::to_value(ThreadSettings::new(vec![]).with_exec_environment(EXEC, None))?;
        assert_eq!(off, plain);
        let exec =
            serde_json::to_value(ThreadSettings::new(vec![]).with_exec_environment(EXEC, Some("/home/workspace")))?;
        assert_eq!(
            exec["environments"],
            json!([{"environmentId": "exec", "cwd": "/home/workspace"}])
        );
        let mut expected = plain.clone();
        expected["environments"] = exec["environments"].clone();
        expected["config"]["features.shell_tool"] = true.into();
        expected["config"]["features.unified_exec"] = true.into();
        expected["config"]["features.view_image"] = true.into();
        assert_eq!(exec, expected);
        assert_eq!(exec["sandbox"], "read-only");
        assert_eq!(exec["approvalPolicy"], "never");
        assert_eq!(
            external_sandbox_policy(),
            json!({"type": "externalSandbox", "networkAccess": "enabled"})
        );
        Ok(())
    }

    #[test]
    fn codex_defaults_drop_every_switch_but_search() -> Result<(), serde_json::Error> {
        let echo = ThreadSettings::new(vec![]).with_web_search("disabled");
        let stock = serde_json::to_value(echo.with_exec_environment(EXEC, Some("/w")).with_codex_defaults())?;
        assert_eq!(
            stock["config"],
            json!({
                "web_search": "disabled",
                "features.code_mode.direct_only_tool_namespaces": ["functions"],
            })
        );
        assert_eq!(stock["environments"], json!([{"environmentId": "exec", "cwd": "/w"}]));
        Ok(())
    }
}
