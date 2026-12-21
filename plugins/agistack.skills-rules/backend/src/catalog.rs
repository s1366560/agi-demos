//! Bounded file reads and revision-bound optional pagination. Existing clients
//! without pagination parameters continue to receive the list directly.
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read};
use std::path::Path;

use agistack_plugin_sdk::native::{PluginHttpRequest, PluginHttpResponse};
use serde::Serialize;
use serde_json::json;

pub(super) const MAX_SKILL_BYTES: usize = 256 * 1024;

fn is_zero(v: &usize) -> bool {
    *v == 0
}

#[derive(Clone, Copy, Default, Hash, Serialize)]
pub(super) struct ScanReport {
    pub read_errors: usize,
    pub oversized: usize,
    pub truncated: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub invalid_frontmatter: usize,
}

pub(super) fn read_text(path: &Path, limit: usize, truncate: bool) -> io::Result<(String, bool)> {
    if !path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    let truncated = bytes.len() > limit;
    if truncated {
        if !truncate {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "skill exceeds the 256 KiB limit",
            ));
        }
        bytes.truncate(limit);
        if let Err(e) = std::str::from_utf8(&bytes) {
            if e.error_len().is_none() {
                bytes.truncate(e.valid_up_to());
            }
        }
    }
    String::from_utf8(bytes)
        .map(|s| (s, truncated))
        .map_err(io::Error::other)
}

impl ScanReport {
    pub(super) fn read(&mut self, path: &Path, limit: usize, truncate: bool) -> Option<String> {
        match read_text(path, limit, truncate) {
            Ok((text, truncated)) => {
                self.truncated += usize::from(truncated);
                Some(text)
            }
            Err(e) => {
                if e.kind() == io::ErrorKind::FileTooLarge {
                    self.oversized += 1;
                } else {
                    self.read_errors += 1;
                }
                None
            }
        }
    }

    pub(super) fn response<'a, T: Serialize + Hash + 'a>(
        &self,
        req: &PluginHttpRequest,
        revision: u32,
        items: impl ExactSizeIterator<Item = &'a T> + Clone,
    ) -> PluginHttpResponse {
        let cursor = req.query_param("cursor");
        let limit = req.query_param("limit");
        if cursor.is_none() && limit.is_none() {
            return PluginHttpResponse::ok_json(&items.collect::<Vec<_>>());
        }
        let Ok(limit @ 1..=128) = limit.unwrap_or("64").parse::<usize>() else {
            return PluginHttpResponse::error(400, "limit must be between 1 and 128");
        };
        let total = items.len();
        // A cursor is a change detector only. The caller's workspace and
        // session are independently reauthorized on every request.
        let mut hasher = DefaultHasher::new();
        (revision, req.query_param("session_id"), self).hash(&mut hasher);
        for item in items.clone() {
            item.hash(&mut hasher);
        }
        let key = format!("{:016x}", hasher.finish());
        let offset = match cursor {
            None => 0,
            Some(cursor) => {
                let Some((version, offset)) = cursor.split_once('.') else {
                    return PluginHttpResponse::error(400, "invalid catalog cursor");
                };
                if version != key {
                    return PluginHttpResponse::error(409, "catalog changed");
                }
                let Some(offset) = offset.parse::<usize>().ok().filter(|n| *n < total) else {
                    return PluginHttpResponse::error(400, "invalid catalog offset");
                };
                offset
            }
        };
        let page = items.skip(offset).take(limit).collect::<Vec<_>>();
        let end = offset + page.len();
        PluginHttpResponse::ok_json(&json!({
            "revision":revision, "total":total, "items":page, "scan":self,
            "next_cursor": (end < total).then(||format!("{key}.{end}")),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_the_requested_prefix_and_reports_oversize_or_invalid_data() {
        let file = std::env::temp_dir().join(format!("catalog-{}", uuid::Uuid::new_v4()));
        std::fs::write(&file, "ab中文").unwrap();
        assert_eq!(read_text(&file, 4, true).unwrap(), ("ab".to_string(), true));
        let mut scan = ScanReport::default();
        assert!(scan.read(&file, 4, false).is_none());
        assert_eq!(scan.oversized, 1);
        std::fs::write(&file, [255, 254]).unwrap();
        assert!(scan.read(&file, 4, true).is_none());
        assert_eq!(scan.read_errors, 1);
        std::fs::remove_file(file).unwrap();
    }
}
