//! A fresh Chrome context owned by a single Electron host process.
use super::*;
use agistack_plugin_sdk::native::management::McpSidecarRequest;

const DEFAULT: &str = "ws://127.0.0.1:9229/api/v1/browser-bridge/ws";

// This is a separate, per-launch credential that opens only a fresh private
// context. Never give an operator's existing browser credentials to a guest.
pub(super) fn configure(
    host: &ScopedHostApi,
    req: &McpSidecarRequest,
    cfg: &mut McpServerConfig,
    hash: Option<&str>,
) -> bool {
    if !host.runtime_profile().eq_ignore_ascii_case("desktop")
        || hash.is_none()
        || req.plugin_id != "agistack.browser"
        || req.name != "agistack_browser"
        || std::env::var_os("AGISTACK_BROWSER_BRIDGE_URL").is_some()
        || std::env::var_os("AGISTACK_BROWSER_BRIDGE_TOKEN").is_some()
    {
        return false;
    }
    let (Ok(port), Ok(ticket)) = (
        std::env::var("AGISTACK_DESKTOP_BRIDGE_PORT"),
        std::env::var("AGISTACK_DESKTOP_BRIDGE_TOKEN"),
    ) else {
        return false;
    };
    bind(&mut cfg.transport, &port, &ticket)
}

fn bind(transport: &mut McpTransportConfig, port: &str, ticket: &str) -> bool {
    let McpTransportConfig::Stdio {
        command,
        args,
        env,
        cwd,
    } = transport
    else {
        return false;
    };
    let Ok(port) = port.parse::<u16>() else {
        return false;
    };
    if port == 0
        || ticket.len() != 64
        || !ticket.bytes().all(|b| b.is_ascii_hexdigit())
        || cwd.is_some()
        || std::path::Path::new(command)
            .file_name()
            .and_then(|s| s.to_str())
            != Some(&format!(
                "agistack-browser-mcp{}",
                std::env::consts::EXE_SUFFIX
            ))
        || !matches!(args.as_slice(), [flag,url] if flag=="--bridge-url" && url==DEFAULT)
        || env.get("AGISTACK_BROWSER_BRIDGE_URL").map(String::as_str) != Some(DEFAULT)
        || !env.keys().all(|k| {
            matches!(
                k.as_str(),
                "AGISTACK_BROWSER_BRIDGE_URL" | "AGISTACK_MCP_INSTANCE_ID"
            )
        })
    {
        return false;
    }
    let url = format!("ws://127.0.0.1:{port}/api/v1/browser-bridge/ws");
    args[1] = url.clone();
    env.insert("AGISTACK_BROWSER_BRIDGE_URL".into(), url);
    env.insert("AGISTACK_BROWSER_BRIDGE_TOKEN".into(), ticket.into());
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_bridge_requires_the_exact_signed_desktop_invocation() {
        let ticket = "a".repeat(64);
        let transport = |url: &str| McpTransportConfig::Stdio {
            command: format!("agistack-browser-mcp{}", std::env::consts::EXE_SUFFIX),
            args: vec!["--bridge-url".into(), url.into()],
            env: [("AGISTACK_BROWSER_BRIDGE_URL".to_owned(), url.to_owned())].into(),
            cwd: None,
        };
        let mut cfg = transport(DEFAULT);
        assert!(bind(&mut cfg, "41501", &ticket));
        let McpTransportConfig::Stdio { args, env, .. } = cfg else {
            panic!()
        };
        assert_eq!(args[1], "ws://127.0.0.1:41501/api/v1/browser-bridge/ws");
        assert_eq!(env["AGISTACK_BROWSER_BRIDGE_URL"], args[1]);
        assert!(env["AGISTACK_BROWSER_BRIDGE_TOKEN"] == ticket);
        for mut cfg in [
            transport("wss://custom.example/ws"),
            transport("ws://localhost:9229/api/v1/browser-bridge/ws"),
        ] {
            assert!(!bind(&mut cfg, "41501", &ticket));
        }
        for port in ["0", "65536", "123@other.com"] {
            assert!(!bind(&mut transport(DEFAULT), port, &ticket));
        }
        assert!(!bind(&mut transport(DEFAULT), "41501", ""));
        let mut cfg = transport(DEFAULT);
        if let McpTransportConfig::Stdio { env, .. } = &mut cfg {
            env.insert("AGISTACK_BROWSER_BRIDGE_TOKEN".into(), "operator".into());
        }
        assert!(!bind(&mut cfg, "41501", &ticket));
    }
}
