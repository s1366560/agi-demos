//! Pure SQL/domain utility helpers for `agistack-storage-pg`:
//! tenant/project normalization, LIKE pattern escaping, deterministic advisory lock keys,
//! NaN/Inf-safe cosine similarity, and fenced lease validation.

use agistack_core::agent::session::{
    ContentBlock, SessionEventPayload, SessionMetaUpdate, DEFAULT_TENANT_ID,
};
use agistack_core::agent::session_lease::SessionLeaseToken;
use agistack_core::ports::{CoreError, CoreResult};

pub const DEFAULT_PROJECT_ID: &str = "default";

pub(crate) fn normalize_tenant(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        DEFAULT_TENANT_ID.to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn normalize_project(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        DEFAULT_PROJECT_ID.to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn now_epoch_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Escape `%`, `_`, and `\` for `ILIKE $pattern ESCAPE '\'`.
pub(crate) fn escape_like_pattern(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            '\0' => {}
            other => out.push(other),
        }
    }
    out
}

/// Strip NUL bytes and trim whitespace before handing user input to `plainto_tsquery`.
pub(crate) fn sanitize_tsquery_input(raw: &str) -> String {
    raw.replace('\0', "").trim().to_string()
}

/// Deterministic 64-bit FNV-1a advisory transaction lock key for `(project_id, session_id)`.
pub(crate) fn advisory_lock_key(project_id: &str, session_id: &str) -> i64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = FNV_OFFSET;
    for byte in project_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash ^= 0xff;
    hash = hash.wrapping_mul(FNV_PRIME);
    for byte in session_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash as i64
}

/// Canonical `(min, max)` lock ordering to guarantee deadlock-free multi-session locks (e.g. fork).
pub(crate) fn canonical_advisory_lock_pair(
    project_id: &str,
    session_a: &str,
    session_b: &str,
) -> (i64, i64) {
    let ka = advisory_lock_key(project_id, session_a);
    let kb = advisory_lock_key(project_id, session_b);
    if ka <= kb {
        (ka, kb)
    } else {
        (kb, ka)
    }
}

/// Persisted lease state read from a locked `session_headers` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RowLeaseState {
    pub owner: Option<String>,
    pub epoch: i64,
    pub expires_at_ms: Option<i64>,
}

impl RowLeaseState {
    pub(crate) fn is_live_at(&self, now_ms: i64) -> bool {
        self.owner.is_some() && self.expires_at_ms.is_some_and(|exp| exp >= now_ms)
    }

    pub(crate) fn can_acquire(&self, requester: &str, now_ms: i64) -> bool {
        match self.owner.as_deref() {
            None => true,
            Some(existing) if existing == requester => true,
            Some(_) => self.expires_at_ms.is_none_or(|exp| exp < now_ms),
        }
    }
}

/// Validate write admission against a locked `session_headers` row's lease columns.
///
/// - When `caller_lease` is `Some(token)`: fails closed unless `owner` and `epoch` match
///   AND the lease has not expired (`expires_at_ms >= now_ms`).
/// - When `caller_lease` is `None`: fails closed if ANY live lease is currently active on
///   the row (`owner.is_some() && expires_at_ms >= now_ms`).
pub(crate) fn validate_write_lease(
    session_id: &str,
    row: &RowLeaseState,
    caller_lease: Option<&SessionLeaseToken>,
    now_ms: i64,
) -> CoreResult<()> {
    match caller_lease {
        Some(token) => {
            if token.session_id != session_id {
                return Err(CoreError::Storage(format!(
                    "lease fence rejected for session '{session_id}': token belongs to '{}'",
                    token.session_id
                )));
            }
            if row.owner.as_deref() != Some(token.owner.as_str()) || row.epoch != token.epoch {
                return Err(CoreError::Storage(format!(
                    "lease fence rejected for session '{session_id}': expected owner '{}' epoch {}, found owner {:?} epoch {}",
                    token.owner, token.epoch, row.owner, row.epoch
                )));
            }
            if !row.expires_at_ms.is_some_and(|exp| exp >= now_ms) {
                return Err(CoreError::Storage(format!(
                    "lease expired for session '{session_id}' (owner '{}', epoch {})",
                    token.owner, token.epoch
                )));
            }
            Ok(())
        }
        None => {
            if row.is_live_at(now_ms) {
                return Err(CoreError::Storage(format!(
                    "session '{session_id}' is currently leased by another writer (lease fence rejected)"
                )));
            }
            Ok(())
        }
    }
}

/// Effective `pinned` value for `update_session_meta` (archiving automatically unpins).
pub(crate) fn effective_meta_pinned(update: &SessionMetaUpdate) -> Option<bool> {
    if update.archived == Some(true) {
        Some(false)
    } else {
        update.pinned
    }
}

/// NaN/Inf-safe cosine similarity matching `SqliteVectorIndex::cosine_similarity` 1:1.
pub(crate) fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        if !x.is_finite() || !y.is_finite() {
            return 0.0;
        }
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if !denom.is_finite() || denom == 0.0 {
        return 0.0;
    }
    let score = dot / denom;
    if score.is_finite() {
        score
    } else {
        0.0
    }
}

pub(crate) fn extract_search_text(payload: &SessionEventPayload) -> String {
    let blocks: &[ContentBlock] = match payload {
        SessionEventPayload::UserMessage { content, .. }
        | SessionEventPayload::AssistantMessage { content, .. }
        | SessionEventPayload::SystemMessage { content, .. }
        | SessionEventPayload::ToolResult { content, .. } => content,
        SessionEventPayload::ToolCall {
            name,
            raw_arguments,
            ..
        } => return format!("{name} {raw_arguments}"),
        _ => return String::new(),
    };
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            ContentBlock::SpillPreview { preview, .. } => Some(preview.as_str()),
            ContentBlock::ImageRef { .. } | ContentBlock::Thinking { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}
