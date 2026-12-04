//! Opt-in text-only spill tools. The trusted host supplies a bound, durable
//! session view, a scope-bound store, and fresh authorization; callers cannot
//! pick a session or scope in JSON. This host is not registered on its own.

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    ports::{CoreError, CoreResult, ToolHost},
    tool_definition::ToolDefinition,
};

use super::{
    session::{ContentBlock, SessionEventPayload, SessionLog, SurfaceOp},
    spill::{
        spill_find, spill_read, validate_spill_key, SpillStorePort, MAX_BLOB_BYTES, MAX_MATCHES,
        MAX_PAGE_BYTES, MAX_PAGE_LINES, MAX_PATTERN_BYTES,
    },
};

const READ: &str = "spill_read";
const GREP: &str = "spill_grep";
const MAX_ARGUMENT_BYTES: usize = 8192;

/// Implemented by the trusted caller, not a tool or model. Recheck the current
/// grant and that the reference still belongs to the authorized durable view.
/// Resolve authorization in the same scope/generation as the bound store.
#[async_trait]
pub trait SpillReadAuthority: Send + Sync {
    async fn permits(&self, session_id: &str, spill_id: &str) -> CoreResult<bool>;
}

pub struct SessionSpillTools<'a> {
    durable: &'a SessionLog,
    store: &'a dyn SpillStorePort,
    authority: &'a dyn SpillReadAuthority,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    spill_id: String,
    #[serde(default)]
    start_byte: usize,
    max_bytes: usize,
    max_lines: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrepArgs {
    spill_id: String,
    #[serde(default)]
    start_byte: usize,
    pattern: String,
    max_matches: usize,
}

fn invalid_input() -> CoreError {
    CoreError::Tool("invalid spill tool arguments".into())
}

fn sanitized_result(err: CoreError) -> CoreError {
    match err {
        CoreError::NotFound => CoreError::NotFound,
        _ => CoreError::Tool("spill operation unavailable".into()),
    }
}

fn arg_schema(fields: Value, required: &[&str]) -> Value {
    let mut properties = json!({
        "spill_id": {"type": "string", "minLength": 1, "maxLength": 256},
        "start_byte": {"type": "integer", "minimum": 0, "maximum": MAX_BLOB_BYTES, "default": 0},
    });
    properties
        .as_object_mut()
        .expect("declared spill properties")
        .extend(
            fields
                .as_object()
                .expect("declared tool-specific properties")
                .clone(),
        );
    json!({
        "type": "object", "additionalProperties": false,
        "properties": properties, "required": required
    })
}

impl<'a> SessionSpillTools<'a> {
    /// Use only a view reconstituted from committed host events. The authority
    /// port checks current state again around each storage read.
    pub fn for_authorized_session(
        durable: &'a SessionLog,
        store: &'a dyn SpillStorePort,
        authority: &'a dyn SpillReadAuthority,
    ) -> Self {
        Self {
            durable,
            store,
            authority,
        }
    }

    // No guessing from storage or trusting a string in arbitrary tool output.
    // Accept the exact active replacement emitted by spill_tool_result. An
    // inherited preview remains displayable, but does not grant child access
    // to the parent's blob or resolve a new blob from the child's namespace.
    fn has_active_spill(&self, spill_id: &str) -> bool {
        self.durable.surface().nodes().iter().any(|&seq| {
            let Some(event) = self.durable.event(seq) else {
                return false;
            };
            let SessionEventPayload::ToolResult { content, .. } = &event.payload else {
                return false;
            };
            content.iter().enumerate().any(|(block, slot)| {
                matches!(slot, ContentBlock::SpillPreview { spill_id: id, .. } if id == spill_id)
                    && self.trace_spill(seq, block, spill_id)
            })
        })
    }

    fn trace_spill(&self, mut seq: u64, block: usize, spill_id: &str) -> bool {
        // A later single-result replacement can spill a second block while
        // retaining the first preview. Trace only these decreasing source links.
        while seq >= self.durable.inherited_event_count() {
            let Some(event) = self.durable.event(seq) else {
                return false;
            };
            let (
                Some(SurfaceOp::Replace {
                    start_seq,
                    end_seq,
                    shadowed_seqs,
                }),
                SessionEventPayload::ToolResult { call_id, .. },
            ) = (&event.surface_op, &event.payload)
            else {
                return false;
            };
            if *start_seq >= seq
                || start_seq != end_seq
                || shadowed_seqs.as_slice() != [*start_seq]
                || event.source_event_seqs.as_slice() != [*start_seq]
            {
                return false;
            }
            let Some(source) = self.durable.event(*start_seq) else {
                return false;
            };
            let SessionEventPayload::ToolResult {
                call_id: original_id,
                content,
                ..
            } = &source.payload
            else {
                return false;
            };
            if original_id != call_id {
                return false;
            }
            match content.get(block) {
                Some(ContentBlock::Text { .. }) => {
                    return spill_id == format!("tool-{start_seq}-{block}")
                }
                Some(ContentBlock::SpillPreview {
                    spill_id: previous, ..
                }) if previous == spill_id => {
                    seq = *start_seq;
                }
                _ => return false,
            }
        }
        false
    }

    async fn check_authority(&self, spill_id: &str) -> CoreResult<()> {
        if self
            .authority
            .permits(self.durable.id(), spill_id)
            .await
            .unwrap_or(false)
        {
            Ok(())
        } else {
            Err(CoreError::NotFound)
        }
    }

    async fn admit(&self, spill_id: &str, start: usize) -> CoreResult<()> {
        if start > MAX_BLOB_BYTES || validate_spill_key(self.durable.id(), spill_id).is_err() {
            return Err(invalid_input());
        }
        if !self.has_active_spill(spill_id) {
            return Err(CoreError::NotFound);
        }
        self.check_authority(spill_id).await
    }

    async fn read(&self, args: ReadArgs) -> CoreResult<Value> {
        if !(4..=MAX_PAGE_BYTES).contains(&args.max_bytes)
            || !(1..=MAX_PAGE_LINES).contains(&args.max_lines)
        {
            return Err(invalid_input());
        }
        self.admit(&args.spill_id, args.start_byte).await?;
        let result = spill_read(
            self.store,
            self.durable.id(),
            &args.spill_id,
            args.start_byte,
            args.max_bytes,
            args.max_lines,
        )
        .await;
        self.check_authority(&args.spill_id).await?;
        let page = result.map_err(sanitized_result)?;
        Ok(json!({"text": page.text, "next_byte": page.next_byte}))
    }

    async fn grep(&self, args: GrepArgs) -> CoreResult<Value> {
        if args.pattern.is_empty()
            || args.pattern.len() > MAX_PATTERN_BYTES
            || !(1..=MAX_MATCHES).contains(&args.max_matches)
        {
            return Err(invalid_input());
        }
        self.admit(&args.spill_id, args.start_byte).await?;
        let result = spill_find(
            self.store,
            self.durable.id(),
            &args.spill_id,
            args.start_byte,
            &args.pattern,
            args.max_matches,
        )
        .await;
        self.check_authority(&args.spill_id).await?;
        let hits = result.map_err(sanitized_result)?;
        let matches: Vec<_> = hits
            .matches
            .iter()
            .map(|hit| json!({"byte_offset": hit.byte_offset, "snippet": hit.snippet}))
            .collect();
        Ok(json!({"matches": matches, "next_byte": hits.next_byte}))
    }
}

#[async_trait]
impl ToolHost for SessionSpillTools<'_> {
    fn list_tools(&self) -> Vec<String> {
        vec![READ.into(), GREP.into()]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        match name {
            READ => Some(ToolDefinition::new(
                READ,
                "Read a bounded UTF-8 page of an authorized spill visible in this session.",
                arg_schema(json!({
                    "max_bytes": {"type": "integer", "minimum": 4, "maximum": MAX_PAGE_BYTES},
                    "max_lines": {"type": "integer", "minimum": 1, "maximum": MAX_PAGE_LINES},
                }), &["spill_id", "max_bytes", "max_lines"]),
            )),
            GREP => Some(ToolDefinition::new(
                GREP,
                "Find literal, case-sensitive matches in an authorized spill visible in this session.",
                arg_schema(json!({
                    "pattern": {"type": "string", "minLength": 1, "maxLength": MAX_PATTERN_BYTES},
                    "max_matches": {"type": "integer", "minimum": 1, "maximum": MAX_MATCHES},
                }), &["spill_id", "pattern", "max_matches"]),
            )),
            _ => None,
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        if input_json.len() > MAX_ARGUMENT_BYTES {
            return Err(invalid_input());
        }
        let value = match tool {
            READ => {
                self.read(serde_json::from_str(input_json).map_err(|_| invalid_input())?)
                    .await?
            }
            GREP => {
                self.grep(serde_json::from_str(input_json).map_err(|_| invalid_input())?)
                    .await?
            }
            _ => return Err(CoreError::NotFound),
        };
        Ok(value.to_string())
    }
}
