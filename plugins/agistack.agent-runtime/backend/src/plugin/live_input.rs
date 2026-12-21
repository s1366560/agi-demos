//! The sender must own the private session. A receipt is reconstructed from
//! the persisted splice, never from an in-memory delivery or progress string.
use super::auth::{check_visibility, validate_session_id};
use super::*;
use agistack_core::agent::session::{
    ContentBlock, InboxTarget, MessageSource, SessionEventPayload,
};
use agistack_harness::runtime::{live_input::LiveInput, InputFence};
use agistack_plugin_sdk::native::{EventEnvelope, RuntimeError};
use sha2::{Digest, Sha256};

fn invalid() -> RuntimeError {
    RuntimeError::Other("Invalid private Agent operation".into())
}

pub(crate) async fn run_fence<'a>(
    rt: &HarnessRuntime,
    env: &'a EventEnvelope,
    sid: &str,
    authorized: &'a (dyn Fn() -> bool + Send + Sync),
) -> RuntimeResult<Option<InputFence<'a>>> {
    if let Some(expect) = env.payload["expected_session_identity"].as_str() {
        if env.source_plugin != "agistack.orchestration" || !env.payload["run_id"].is_null() {
            return Err(invalid());
        }
        let header = rt
            .read_session_header(sid)
            .await
            .map_err(|_| invalid())?
            .ok_or_else(invalid)?;
        if !header.visibility.is_public()
            || header.tenant_id != env.tenant_id
            || expect != format!("{}:{}", rt.session_project_id(), header.created_at_ms)
        {
            return Err(invalid());
        }
        let message_id = env.payload["occurrence_id"]
            .as_str()
            .filter(|v| v.starts_with("schedule:shared-") && v.len() < 128)
            .ok_or_else(invalid)?;
        return Ok(Some(InputFence {
            operation_attempt: None,
            admission: None,
            sender: None,
            message_id,
            session_created_at_ms: header.created_at_ms,
            authorized,
        }));
    }
    if env.payload["run_id"].is_null() {
        return Ok(None);
    }
    let run = env.payload["run_id"].as_str().ok_or_else(invalid)?;
    let private = events::private_caller(env).ok_or_else(invalid)?;
    if uuid::Uuid::parse_str(run).is_err() {
        return Err(invalid());
    }
    let sid = validate_session_id(sid).map_err(|e| e.into_runtime_error())?;
    let header = rt
        .read_session_header(sid)
        .await
        .map_err(|_| invalid())?
        .ok_or_else(invalid)?;
    check_visibility(&header, Some(private)).map_err(|e| e.into_runtime_error())?;
    Ok(Some(InputFence {
        operation_attempt: None,
        admission: None,
        message_id: run,
        session_created_at_ms: header.created_at_ms,
        sender: None,
        authorized,
    }))
}

impl AgentRuntimePlugin {
    pub(super) fn register_live_input(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let h = self.harness.clone();
        let scoped = host.clone();
        events::register(
            host,
            events::STEER_PRIVATE,
            Arc::new(move |env| {
                let rt = h.clone();
                let scoped = scoped.clone();
                Box::pin(async move { handle(&rt, &scoped, &env).await })
            }),
        )
    }
}

async fn handle(
    rt: &HarnessRuntime,
    host: &ScopedHostApi,
    env: &EventEnvelope,
) -> RuntimeResult<Value> {
    let p = &env.payload;
    let sid = p["session_id"].as_str().ok_or_else(invalid)?;
    let authorized = || {
        host.check_principal_permission(&env.to_principal(), "agistack.agent-runtime:write")
            .is_ok()
    };
    let fence = run_fence(rt, env, sid, &authorized)
        .await?
        .ok_or_else(invalid)?;
    let run = fence.message_id;
    let id = p["steer_id"].as_str().ok_or_else(invalid)?;
    let digest = p["digest"].as_str().ok_or_else(invalid)?;
    let revision = p["revision"].as_u64();
    let text = match p["mode"].as_str() {
        Some("submit") => Some(p["message"].as_str().ok_or_else(invalid)?),
        Some("query") if p["message"].is_null() => None,
        _ => return Err(invalid()),
    };
    if uuid::Uuid::parse_str(id).is_err()
        || digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        || (!p["revision"].is_null() && revision.is_none_or(|r| r > u32::MAX as u64))
        || text.is_some_and(|s| s.trim().is_empty() || s.len() > 65536 || hash(s) != digest)
    {
        return Err(invalid());
    }
    let prefix = format!("private-steer:{id}:");
    let key = format!("{prefix}{run}:{}:{digest}", p["revision"]);
    let reply = |status: &str, seq: Option<u64>| {
        json!({"session_id":sid,"run_id":run,"steer_id":id,
        "digest":digest,"revision":revision,"status":status,"event_seq":seq})
    };
    let log = rt.load_session(sid).await.map_err(|_| invalid())?;
    if !(fence.authorized)() {
        return Err(invalid());
    }
    let mut matches_run = false;
    for event in log.iter_events() {
        let SessionEventPayload::InboxSpliced {
            target, inserted, ..
        } = &event.payload
        else {
            continue;
        };
        if *target == InboxTarget::NextTurn {
            if let Some(start) = inserted
                .iter()
                .rev()
                .find(|v| v.source == MessageSource::User)
            {
                matches_run = start.message_id == run;
            }
            continue;
        }
        if let Some(input) = inserted.iter().find(|i| i.message_id.starts_with(&prefix)) {
            if input.message_id != key
                || !matches!(&input.source, MessageSource::Injected {producer, ..} if producer=="private-delegation")
                || !matches!(input.content.as_slice(), [ContentBlock::Text{text}] if hash(text)==digest)
            {
                return Ok(reply("rejected", None));
            }
            if !matches_run {
                return Ok(reply("unknown", None));
            }
            return Ok(reply("accepted", Some(event.seq)));
        }
    }
    let status = rt
        .live_input_for_tenant(sid, &env.tenant_id, &fence, id, &key, text)
        .await;
    Ok(reply(
        match status {
            LiveInput::Queued => "queued",
            LiveInput::Rejected => "rejected",
            LiveInput::Unknown => "unknown",
        },
        None,
    ))
}

fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}
