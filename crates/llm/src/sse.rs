//! Chunk-boundary-safe Server-Sent Events (SSE) parser for streaming LLM APIs.
//!
//! Handles arbitrary TCP/HTTP chunk splits (including split multi-byte UTF-8
//! sequences via `Vec<u8>` line buffering), both `\n` and `\r\n` endings,
//! multi-line `data:` concatenation, and named `event:` headers.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

#[derive(Debug, Default)]
pub struct SseParser {
    buf: Vec<u8>,
    pub(crate) malformed: bool,
    current_event: Option<String>,
    data_lines: Vec<String>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Push raw bytes from the HTTP response stream and emit any complete SSE events.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line_bytes = self.buf.drain(..=pos).collect::<Vec<u8>>();
            if line_bytes.ends_with(b"\n") {
                line_bytes.pop();
            }
            if line_bytes.ends_with(b"\r") {
                line_bytes.pop();
            }
            let Ok(line) = std::str::from_utf8(&line_bytes) else {
                self.malformed = true;
                return out;
            };
            if let Some(ev) = self.process_line(line) {
                out.push(ev);
            }
        }
        out
    }

    /// Flush any trailing buffered frame at EOF.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        if !self.buf.is_empty() {
            let mut tail = std::mem::take(&mut self.buf);
            if tail.ends_with(b"\r") {
                tail.pop();
            }
            let Ok(line) = std::str::from_utf8(&tail) else {
                self.malformed = true;
                return out;
            };
            if let Some(ev) = self.process_line(line) {
                out.push(ev);
            }
        }
        if let Some(ev) = self.flush_event() {
            out.push(ev);
        }
        out
    }

    fn process_line(&mut self, line: &str) -> Option<SseEvent> {
        if line.is_empty() {
            return self.flush_event();
        }
        if line.starts_with(':') {
            return None;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            self.current_event = Some(rest.trim_start().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            self.data_lines.push(payload.to_string());
        }
        None
    }

    fn flush_event(&mut self) -> Option<SseEvent> {
        if self.data_lines.is_empty() && self.current_event.is_none() {
            return None;
        }
        let data = self.data_lines.join("\n");
        self.data_lines.clear();
        let event = self.current_event.take();
        if data.is_empty() && event.is_none() {
            return None;
        }
        Some(SseEvent { event, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_utf8_does_not_rewrite_an_argument() {
        let mut parser = SseParser::new();
        assert!(parser.push(b"data: {\"path\":\"a\xff\"}\n\n").is_empty());
        assert!(parser.malformed);
    }

    #[test]
    fn handles_split_utf8_crlf_and_multiline_events() {
        let mut parser = SseParser::new();
        let raw = "event: content_block_delta\r\ndata: {\"text\":\"你好\"}\r\n\r\ndata: [DONE]\n\n";
        let bytes = raw.as_bytes();
        let mut events = Vec::new();
        // Feed 2 bytes at a time to deliberately split multi-byte UTF-8 sequences.
        for chunk in bytes.chunks(2) {
            events.extend(parser.push(chunk));
        }
        events.extend(parser.finish());
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event.as_deref(), Some("content_block_delta"));
        assert_eq!(events[0].data, "{\"text\":\"你好\"}");
        assert_eq!(events[1].event, None);
        assert_eq!(events[1].data, "[DONE]");
    }
}
