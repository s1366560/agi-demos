//! A saved target is evidence for comparison only. Resolve the original
//! arguments through the current host grants before touching a file.
use super::*;
use agistack_core::agent::session::{ContentBlock, SessionEventPayload as Event, SessionLog};
use agistack_core::fs_port::FsEntryKind;
use agistack_core::ports::CoreError;
use std::collections::BTreeSet;

fn stale() -> CoreError {
    CoreError::Storage("stale checkpoint: file version unconfirmed".into())
}

fn required_turns(log: &SessionLog, turn: u32) -> CoreResult<BTreeSet<u32>> {
    let mut turns = BTreeSet::from([turn]);
    for event in log
        .iter_events()
        .rev()
        .take_while(|e| e.seq >= log.inherited_event_count())
    {
        let Event::PluginCustom {
            plugin_id,
            event_type,
            payload,
        } = &event.payload
        else {
            continue;
        };
        if plugin_id != agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID
            || event_type != "operation.bound.v1"
            || payload["parent"].is_null()
        {
            continue;
        }
        let Some(current) = payload["turn"].as_u64().and_then(|v| u32::try_from(v).ok()) else {
            continue;
        };
        if turns.contains(&current) {
            let parent = payload["parent"]["turn"]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v < current)
                .ok_or_else(stale)?;
            turns.insert(parent);
        }
    }
    Ok(turns)
}

struct Snapshot {
    paths: BTreeSet<String>,
    version: String,
}

fn files(log: &SessionLog, turn: u32) -> CoreResult<BTreeMap<String, Snapshot>> {
    let turns = required_turns(log, turn)?;
    let mut calls = BTreeMap::new();
    let mut files = BTreeMap::<String, Snapshot>::new();
    for event in log.iter_events().skip(log.inherited_event_count() as usize) {
        match &event.payload {
            Event::ToolCall {
                turn,
                step,
                call_id,
                name,
                raw_arguments,
            } if turns.contains(turn)
                && matches!(name.as_str(), "read" | "write" | "edit" | "patch") =>
            {
                if calls.insert((turn, step, call_id), raw_arguments).is_some() {
                    return Err(stale());
                }
            }
            Event::ToolResult {
                turn,
                step,
                call_id,
                is_error,
                content,
                ..
            } => {
                let Some(args) = calls.remove(&(turn, step, call_id)) else {
                    continue;
                };
                if *is_error {
                    continue;
                }
                let arguments: Value = serde_json::from_str(args).map_err(|_| stale())?;
                let path = arguments["path"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(stale)?;
                let Some(ContentBlock::Text { text }) = content.first() else {
                    return Err(stale());
                };
                let receipt: Value = serde_json::from_str(text).map_err(|_| stale())?;
                let key = receipt["resolved"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(stale)?;
                let version = receipt["fs_version"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(stale)?;
                let snapshot = files.entry(key.to_owned()).or_insert_with(|| Snapshot {
                    paths: BTreeSet::new(),
                    version: String::new(),
                });
                snapshot.paths.insert(path.to_owned());
                snapshot.version = version.to_owned();
            }
            _ => {}
        }
    }
    if !calls.is_empty() {
        return Err(stale());
    }
    Ok(files)
}

impl FsObservationPolicy {
    /// Compare each canonical target once, using the latest successful result
    /// across the resume chain. Never seed write permissions from a receipt.
    /// Read-only preflight uses current grants without touching the active
    /// caller's observations or changing its mounted workspace.
    pub(crate) async fn preflight_checkpoint(
        &self,
        log: &SessionLog,
        turn: u32,
        roots: Vec<PathBuf>,
    ) -> CoreResult<()> {
        let probe = Self {
            inner: Default::default(),
            observer: None,
            ..self.clone()
        };
        probe.set_session_workspaces(log.id(), roots);
        probe.verify_checkpoint(log, turn).await
    }

    pub(crate) async fn verify_checkpoint(&self, log: &SessionLog, turn: u32) -> CoreResult<()> {
        for (key, snapshot) in files(log, turn)? {
            for (i, path) in snapshot.paths.into_iter().enumerate() {
                let AuthorizedWorkspace::Authorized(root, relative) = self
                    .resolve_authorized_workspace(log.id(), None, &path)
                    .await
                else {
                    return Err(stale());
                };
                let target = self
                    .resolve_target(&root, &relative)
                    .await
                    .map_err(|_| stale())?;
                if target.target_key != key {
                    return Err(stale());
                }
                if i == 0 {
                    let (actual, info) = self
                        .resolve_and_stat(&root, &relative)
                        .await
                        .map_err(|_| stale())?;
                    let info = info.ok_or_else(stale)?;
                    if actual.target_key != key
                        || info.target.target_key != key
                        || info.kind != FsEntryKind::File
                        || info.version.as_str() != snapshot.version
                    {
                        return Err(stale());
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "fs_observation_checkpoint_tests.rs"]
mod tests;
