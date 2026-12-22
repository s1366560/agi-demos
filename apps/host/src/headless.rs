//! Headless CLI execution loop (`agistack-host --profile headless`) over `HostEventBus`.

use agistack_harness::acp_bus::ensure_agent_runtime_active;
use agistack_harness::event_contracts::TOPIC_AGENT_CMD_SEND;
use agistack_runtime::{EventEnvelope, HostKernel, PrincipalContext};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::cli::HostCli;

pub(crate) async fn run_headless(
    cli: &HostCli,
    kernel: &HostKernel,
) -> Result<(), Box<dyn std::error::Error>> {
    ensure_agent_runtime_active(kernel).map_err(std::io::Error::other)?;
    let principal = PrincipalContext::local_desktop();

    if let Some(prompt) = &cli.prompt {
        let resp = kernel
            .events()
            .request(EventEnvelope::new(
                TOPIC_AGENT_CMD_SEND,
                "host.headless",
                &principal,
                json!({
                    "session_id": cli.session_id,
                    "message": prompt,
                    "preset_id": cli.preset,
                    "attachment_ids": [],
                }),
            ))
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        println!("{resp}");
        return Ok(());
    }

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == "/exit" {
            break;
        }
        let resp = kernel
            .events()
            .request(EventEnvelope::new(
                TOPIC_AGENT_CMD_SEND,
                "host.headless",
                &principal,
                json!({
                    "session_id": cli.session_id,
                    "message": trimmed,
                    "preset_id": cli.preset,
                    "attachment_ids": [],
                }),
            ))
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        if let Some(text) = resp.get("final_text").and_then(Value::as_str) {
            println!("{text}");
        }
    }
    Ok(())
}
