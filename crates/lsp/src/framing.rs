//! LSP JSON-RPC `Content-Length` framing over async byte streams.

use serde_json::Value;
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_LSP_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum FramingError {
    #[error("LSP stream closed unexpectedly")]
    Eof,
    #[error("invalid LSP header: {0}")]
    InvalidHeader(String),
    #[error("LSP message exceeds maximum allowed size ({0} bytes)")]
    Oversized(usize),
    #[error("LSP JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("LSP I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Write a single JSON-RPC message with standard `Content-Length` framing.
pub async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Value,
) -> Result<(), FramingError> {
    let payload = serde_json::to_vec(message)?;
    let header = format!("Content-Length: {}\r\n\r\n", payload.len());
    writer.write_all(header.as_bytes()).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Read a single `Content-Length`-framed JSON-RPC message.
pub async fn read_message<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Value, FramingError> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Err(FramingError::Eof);
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            if name.eq_ignore_ascii_case("Content-Length") {
                let len = val
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| FramingError::InvalidHeader(trimmed.to_string()))?;
                content_length = Some(len);
            }
        }
    }

    let len = content_length
        .ok_or_else(|| FramingError::InvalidHeader("missing Content-Length".into()))?;
    if len > MAX_LSP_MESSAGE_BYTES {
        return Err(FramingError::Oversized(len));
    }

    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn round_trips_utf8_content_length_messages() {
        let msg = json!({"jsonrpc":"2.0","id":1,"result":{"contents":"你好世界"}});
        let mut wire = Vec::new();
        write_message(&mut wire, &msg).await.unwrap();

        let mut reader = BufReader::new(wire.as_slice());
        let decoded = read_message(&mut reader).await.unwrap();
        assert_eq!(decoded, msg);
    }
}
