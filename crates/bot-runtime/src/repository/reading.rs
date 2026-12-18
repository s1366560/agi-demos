//! Whole-source reads through the normal scoped tool pipeline.
use super::*;
use sha2::{Digest, Sha256};

const PAGE_LINES: u32 = 2_000;
const INVALID: &str = "Incomplete or inconsistent workspace read evidence";

#[derive(Default)]
pub(super) struct Source {
    pub path: String,
    pub version: String,
    pub lines: u32,
    pub body: String,
    pub calls: Vec<String>,
    total: u32,
}

#[derive(Deserialize)]
struct Page {
    path: String,
    fs_version: String,
    offset_line: u32,
    returned_lines: u32,
    total_lines: u32,
    truncated_bytes: bool,
    truncated: bool,
    content: String,
}

fn source_path(path: &str) -> bool {
    !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path.split('/').enumerate().all(|(i, part)| {
            !part.is_empty()
                && (!part.starts_with('.') || i == 0 && matches!(part, ".github" | ".githooks"))
        })
}

impl Source {
    pub(super) fn new(path: &str) -> Self {
        Self {
            path: path.to_owned(),
            ..Self::default()
        }
    }

    // Only bytes surviving the tool pipeline are reviewable. The provider
    // can return more lines than the presenter delivers in a single page.
    fn append(&mut self, workspace: &str, call: &str, mut reply: Value) -> Result<bool> {
        if reply["denied"] != false || reply["read_receipt"]["failed"] != false {
            return Err(INVALID.into());
        }
        let proof: BotReadReceipt =
            serde_json::from_value(reply["read_receipt"].take()).map_err(|_| INVALID)?;
        let raw = reply["output"]
            .as_str()
            .filter(|s| s.len() <= 32_768)
            .ok_or(INVALID)?;
        let page: Page = serde_json::from_str(raw).map_err(|_| INVALID)?;
        let first = self.lines.checked_add(1).ok_or(INVALID)?;
        if proof.call_id != call
            || proof.workspace != workspace
            || proof.path != self.path
            || page.path != self.path
            || page.fs_version.is_empty()
            || proof.version != page.fs_version
            || reply["observation"]["version"] != proof.version
            || (!self.calls.is_empty()
                && (self.total != page.total_lines || self.version != proof.version))
            || proof.requested_offset != Some(first)
            || proof.requested_limit != Some(PAGE_LINES)
            || proof.offset_line != first
            || page.offset_line != first
            || page.truncated_bytes
            || proof.truncated != page.truncated
            || proof.returned_lines != page.returned_lines
            || page.returned_lines > PAGE_LINES
            || self
                .lines
                .checked_add(page.returned_lines)
                .is_none_or(|n| n > page.total_lines)
            || proof.delivered_lines > proof.returned_lines
            || proof.truncated != (proof.delivered_lines < proof.returned_lines)
            || (proof.delivered_lines == 0 && page.total_lines != 0)
            || page.content.lines().count() != proof.delivered_lines as usize
            || page.content.contains('\0')
        {
            return Err(INVALID.into());
        }
        let mut body = String::with_capacity(page.content.len());
        for (index, row) in page.content.lines().enumerate() {
            let line = row
                .strip_prefix(&format!("{}: ", first + index as u32))
                .ok_or(INVALID)?;
            let marker = line.trim();
            if marker.starts_with("-----BEGIN ") && marker.ends_with("PRIVATE KEY-----") {
                return Err("Private key material cannot be included in a review".into());
            }
            body.push_str(line);
            body.push('\n');
        }
        self.body.push_str(&body);
        self.calls.push(proof.call_id);
        self.version = proof.version;
        self.total = page.total_lines;
        self.lines += proof.delivered_lines;
        Ok(self.lines == self.total)
    }
}

impl Runtime {
    pub(super) async fn read_source(
        &self,
        c: &Caller,
        j: &Job,
        path: &str,
        binding: &str,
    ) -> Result<Source> {
        if !source_path(path)
            || binding.is_empty()
            || j.config.workspace.is_empty()
            || !j.config.tools.iter().any(|name| name == "read")
            || (j.once_workspace
                && j.approval_bindings
                    .as_ref()
                    .and_then(|b| b.get("read"))
                    .map(String::as_str)
                    != Some(binding))
        {
            return Err("Workspace source outside the authorized read scope".into());
        }
        // The batch owns the task fence and live Bot grants. Recheck the
        // principal and lease deadline across every asynchronous page.
        let authorized =
            || j.expires() > now() && self.ports.authorized(c, "tools.invoke.bot_workspace");
        let workspace = format!("{:x}", Sha256::digest(binding.as_bytes()));
        let mut source = Source::new(path);
        while authorized() {
            let call = id();
            let offset = source.lines.checked_add(1).ok_or(INVALID)?;
            let request = json!({
                "tool":"read", "workspace":j.config.workspace, "binding":binding,
                "arguments":{"path":path,"offset_line":offset,"limit_lines":PAGE_LINES},
                "task_id":j.task.task_id, "call_id":call, "allow_network":false,
                "timeout_ms":120_000
            });
            let reply = self.ports.request(c, "tools.invoke", request).await?;
            if !authorized() {
                break;
            }
            if source.append(&workspace, &call, reply)? {
                return Ok(source);
            }
        }
        Err("Workspace read grant or lease expired".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(id: &str, first: u32, total: u32, content: &str) -> Value {
        let count = content.lines().count() as u32;
        let returned = total + 1 - first;
        let truncated = count < returned;
        json!({
            "denied":false,
            "observation":{"version":"v1"},
            "read_receipt": {
                "call_id":id, "path":"src/file.rs", "workspace":"root", "version":"v1",
                "offset_line":first, "requested_offset":first, "requested_limit":PAGE_LINES,
                "delivered_lines":count, "returned_lines":returned,
                "truncated":truncated,"failed":false
            },
            "output":json!({
                "path":"src/file.rs","fs_version":"v1","offset_line":first,
                "returned_lines":returned,"total_lines":total,"truncated_bytes":false,
                "truncated":truncated,"content":content
            }).to_string()
        })
    }

    #[test]
    fn resumes_after_last_delivered_line_even_if_provider_returned_more() {
        let mut src = Source::new("src/file.rs");
        assert!(!src
            .append("root", "first", page("first", 1, 4, "1: 水\n2: 9: literal"))
            .unwrap());
        assert_eq!(src.lines, 2);
        assert!(src
            .append("root", "second", page("second", 3, 4, "3: three\n4: "))
            .unwrap());
        assert_eq!(src.body, "水\n9: literal\nthree\n\n");
        assert_eq!(src.lines, 4);
        assert_eq!(src.calls, ["first", "second"]);
        assert_eq!(src.version, "v1");
    }

    #[test]
    fn empty_file_needs_a_receipt_and_a_nonempty_file_must_advance() {
        let mut src = Source::new("src/file.rs");
        assert!(src.append("root", "a", page("a", 1, 1, "")).is_err());
        assert!(src.append("root", "b", page("b", 1, 0, "")).unwrap());
        assert_eq!(src.lines, 0);
        assert_eq!(src.calls, ["b"]);
    }

    #[test]
    fn rejects_gaps_replays_spoofed_receipts_and_changed_sources() {
        let mut src = Source::new("src/file.rs");
        src.append("root", "a", page("a", 1, 3, "1: first"))
            .unwrap();
        let good = page("b", 2, 3, "2: next\n3: end");
        let mut changed = good.clone();
        let mut body: Value = serde_json::from_str(good["output"].as_str().unwrap()).unwrap();
        body["fs_version"] = json!("v2");
        changed["observation"]["version"] = json!("v2");
        changed["read_receipt"]["version"] = json!("v2");
        changed["output"] = json!(body.to_string());
        let mut too_large = good.clone();
        body["fs_version"] = json!("v1");
        body["truncated_bytes"] = json!(true);
        too_large["output"] = json!(body.to_string());
        for invalid in [
            changed,
            too_large,
            page("b", 3, 3, "3: gap"),
            page("b", 2, 3, "2: next\n2: repeat"),
            page("b", 2, 2, "2: changed length"),
            page("other", 2, 3, "2: next"),
            page("b", 1, 3, "1: same"),
        ] {
            assert!(src.append("root", "b", invalid).is_err());
        }
        assert!(src.append("foreign", "b", good.clone()).is_err());
        let mut denied = good.clone();
        denied["denied"] = json!(true);
        assert!(src.append("root", "b", denied).is_err());
        let mut forged = good.clone();
        forged["read_receipt"]["path"] = json!("other.rs");
        assert!(src.append("root", "b", forged).is_err());
        assert_eq!(src.lines, 1);
        assert_eq!(src.body, "first\n");
        assert!(src.append("root", "b", good).unwrap());
    }

    #[test]
    fn source_names_must_be_canonical_relative_paths() {
        for path in [
            "",
            ".",
            "/file",
            "../file",
            "a/../b",
            "a//b",
            "a\\b",
            "a/.env",
            ".git/config",
            "C:/source",
        ] {
            assert!(!source_path(path));
        }
        assert!(source_path(".github/workflows/test.yml"));
    }
}
