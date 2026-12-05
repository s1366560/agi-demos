//! Lossless, scoped storage for oversized textual tool output. Only bounded
//! previews and pages leave the store through these helpers.

use std::sync::Arc;

use async_trait::async_trait;

use crate::ports::{CoreError, CoreResult};

pub const MAX_BLOB_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_INLINE_BYTES: usize = 32 * 1024;
pub const MAX_PREVIEW_BYTES: usize = 2048;
const MAX_PREVIEW_HEAD_LINES: usize = 80;
const MAX_PREVIEW_TAIL_LINES: usize = 40;
pub const MAX_PAGE_BYTES: usize = 4096;
pub const MAX_PAGE_LINES: usize = 100;
pub const MAX_MATCHES: usize = 32;
pub(super) const MAX_PATTERN_BYTES: usize = 256;
const MAX_SNIPPET_BYTES: usize = 256;

#[async_trait]
pub trait SpillStorePort: Send + Sync {
    /// A trusted host binds authorization before providing a store. A duplicate
    /// ID may succeed only for the exact same bytes in the same session.
    async fn save(&self, session_id: &str, spill_id: &str, content: &str) -> CoreResult<()>;
    async fn load(&self, session_id: &str, spill_id: &str) -> CoreResult<Option<Arc<str>>>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum ToolText {
    Inline(String),
    Spilled {
        spill_id: String,
        total_bytes: usize,
        head: String,
        tail: String,
        omitted_bytes: usize,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct SpillPage {
    pub text: String,
    pub next_byte: Option<usize>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SpillMatch {
    pub byte_offset: usize,
    pub snippet: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SpillSearch {
    pub matches: Vec<SpillMatch>,
    pub next_byte: Option<usize>,
}

fn floor_boundary(content: &str, mut byte: usize) -> usize {
    byte = byte.min(content.len());
    while !content.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

fn ceil_boundary(content: &str, mut byte: usize) -> usize {
    byte = byte.min(content.len());
    while !content.is_char_boundary(byte) {
        byte += 1;
    }
    byte
}

fn is_key(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

pub fn validate_spill_key(session_id: &str, spill_id: &str) -> CoreResult<()> {
    if !is_key(session_id) || !is_key(spill_id) {
        return Err(CoreError::Tool("invalid spill identity".into()));
    }
    Ok(())
}

pub async fn spill_if_needed(
    store: &dyn SpillStorePort,
    session_id: &str,
    spill_id: &str,
    content: &str,
    inline_bytes: usize,
) -> CoreResult<ToolText> {
    if content.len() <= inline_bytes.min(MAX_INLINE_BYTES) {
        return Ok(ToolText::Inline(content.into()));
    }
    validate_spill_key(session_id, spill_id)?;
    if content.len() > MAX_BLOB_BYTES {
        return Err(CoreError::Tool(
            "spill text exceeds storage byte limit".into(),
        ));
    }
    store.save(session_id, spill_id, content).await?;
    // Leave at least one byte in the omitted middle. Neither a long line nor
    // a multibyte character can bypass the combined head/tail byte cap.
    let half = (MAX_PREVIEW_BYTES / 2).min((content.len() - 1) / 2);
    let head_line_end = content
        .match_indices('\n')
        .nth(MAX_PREVIEW_HEAD_LINES - 1)
        .map_or(content.len(), |(index, _)| index + 1);
    let tail_line_start = content
        .strip_suffix('\n')
        .unwrap_or(content)
        .rmatch_indices('\n')
        .nth(MAX_PREVIEW_TAIL_LINES - 1)
        .map_or(0, |(index, _)| index + 1);
    let head_end = floor_boundary(content, half.min(head_line_end));
    let tail_start = ceil_boundary(content, (content.len() - half).max(tail_line_start));
    Ok(ToolText::Spilled {
        spill_id: spill_id.into(),
        total_bytes: content.len(),
        head: content[..head_end].into(),
        tail: content[tail_start..].into(),
        omitted_bytes: tail_start - head_end,
    })
}

async fn load_at(
    store: &dyn SpillStorePort,
    session_id: &str,
    spill_id: &str,
    start_byte: usize,
) -> CoreResult<Arc<str>> {
    validate_spill_key(session_id, spill_id)?;
    let content = store
        .load(session_id, spill_id)
        .await?
        .ok_or(CoreError::NotFound)?;
    if content.len() > MAX_BLOB_BYTES {
        return Err(CoreError::Storage("stored spill exceeds byte limit".into()));
    }
    if !content.is_char_boundary(start_byte) {
        return Err(CoreError::Tool(
            "spill cursor is not a valid UTF-8 byte boundary".into(),
        ));
    }
    Ok(content)
}

/// Read UTF-8 bytes with a line cap. Use the returned byte cursor to resume
/// within a line as well as at a newline, without dropping delimiters.
pub async fn spill_read(
    store: &dyn SpillStorePort,
    session_id: &str,
    spill_id: &str,
    start_byte: usize,
    max_bytes: usize,
    max_lines: usize,
) -> CoreResult<SpillPage> {
    if !(4..=MAX_PAGE_BYTES).contains(&max_bytes) || !(1..=MAX_PAGE_LINES).contains(&max_lines) {
        return Err(CoreError::Tool("spill page limits out of bounds".into()));
    }
    let content = load_at(store, session_id, spill_id, start_byte).await?;
    let end_byte = floor_boundary(&content, start_byte.saturating_add(max_bytes));
    let available = &content[start_byte..end_byte];
    let body_len: usize = available
        .split_inclusive('\n')
        .take(max_lines)
        .map(str::len)
        .sum();
    let next = start_byte + body_len;
    Ok(SpillPage {
        text: available[..body_len].into(),
        next_byte: (next < content.len()).then_some(next),
    })
}

/// Literal case-sensitive search. Snippets are bounded UTF-8, and the next
/// cursor points at the first not-yet-returned non-overlapping match.
pub async fn spill_find(
    store: &dyn SpillStorePort,
    session_id: &str,
    spill_id: &str,
    start_byte: usize,
    pattern: &str,
    max_matches: usize,
) -> CoreResult<SpillSearch> {
    if pattern.is_empty()
        || pattern.len() > MAX_PATTERN_BYTES
        || !(1..=MAX_MATCHES).contains(&max_matches)
    {
        return Err(CoreError::Tool("spill search limits out of bounds".into()));
    }
    let content = load_at(store, session_id, spill_id, start_byte).await?;
    let mut found = content[start_byte..].match_indices(pattern);
    let mut matches = Vec::with_capacity(max_matches);
    for (relative, _) in found.by_ref().take(max_matches) {
        let byte_offset = start_byte + relative;
        let before = (MAX_SNIPPET_BYTES - pattern.len()).min(48);
        let begin = ceil_boundary(&content, byte_offset.saturating_sub(before));
        let end = floor_boundary(&content, begin.saturating_add(MAX_SNIPPET_BYTES));
        matches.push(SpillMatch {
            byte_offset,
            snippet: content[begin..end].into(),
        });
    }
    Ok(SpillSearch {
        matches,
        next_byte: found.next().map(|(relative, _)| start_byte + relative),
    })
}
