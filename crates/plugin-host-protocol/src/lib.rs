//! Private, versioned stdio protocol shared by the host and agistack-plugin-host.
//! A child serves one immutable module. Request IDs identify live calls in that
//! child only. The parent retains the principal, grants and execution context.
use std::io;

use agistack_plugin_abi::{PluginError, PluginManifestV2};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const VERSION: u32 = 1;
pub const MAX_IN_FLIGHT: usize = 16;
pub const MAX_HOST_CALLS: u32 = 128;
const MIB: usize = 1024 * 1024;
pub const MAX_WASM_BYTES: usize = 32 * MIB;
pub const MAX_GUEST_FRAME_BYTES: usize = 4 * MIB;
// The two guest buffers (request and settings) are individually capped at 4 MiB.
const FRAME_LIMIT: usize = 2 * MAX_GUEST_FRAME_BYTES + 4096;
// Only the first parent frame can carry a base64 module, manifest and settings.
const INIT_LIMIT: usize = 52 * MIB;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HostFrame {
    Validate {
        version: u32,
        manifest: Box<PluginManifestV2>,
        wasm: String,
    },
    Init {
        version: u32,
        manifest: Box<PluginManifestV2>,
        wasm: String,
        config: Value,
    },
    Invoke {
        id: u64,
        kind: u32,
        config: Value,
        request: Value,
    },
    Reply {
        id: u64,
        call_id: u32,
        result: Result<Value, PluginError>,
    },
    Cancel {
        id: u64,
    },
    Shutdown,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkerFrame {
    Ready {
        version: u32,
    },
    Rejected,
    /// Emitted at most once after a worker running portable bytecode swaps to native code.
    Promoted,
    Call {
        id: u64,
        call_id: u32,
        call: HostCall,
    },
    Response {
        id: u64,
        result: Result<Value, PluginError>,
    },
}

/// The complete worker import surface. Neither a caller nor a grant can be supplied.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HostCall {
    EventsRequest {
        topic: String,
        payload: Value,
    },
    EventsRequestBound {
        target_plugin_id: String,
        topic: String,
        payload: Value,
    },
    EventsRequestCapabilityBound {
        capability: String,
        topic: String,
        payload: Value,
    },
}

pub fn encode_wasm(bytes: &[u8]) -> io::Result<String> {
    if bytes.len() > MAX_WASM_BYTES {
        return Err(invalid_frame());
    }
    Ok(STANDARD.encode(bytes))
}

/// Reject oversized input before decoding, including the final block's padding.
pub fn decode_wasm(encoded: &str) -> io::Result<Vec<u8>> {
    if encoded.len() > MAX_WASM_BYTES.div_ceil(3) * 4 {
        return Err(invalid_frame());
    }
    let bytes = STANDARD.decode(encoded).map_err(|_| invalid_frame())?;
    if bytes.len() > MAX_WASM_BYTES {
        return Err(invalid_frame());
    }
    Ok(bytes)
}

pub fn invalid_frame() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid plugin host frame")
}

/// Reads a single big-endian length-prefixed JSON value. Never cancel the read
/// mid-frame unless also closing its stream.
pub async fn read_frame<T: DeserializeOwned>(
    input: &mut (impl AsyncRead + Unpin),
) -> io::Result<T> {
    read_optional(input, FRAME_LIMIT)
        .await?
        .ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
}

/// The worker accepts a module only in the opening handshake.
pub async fn read_handshake(input: &mut (impl AsyncRead + Unpin)) -> io::Result<Option<HostFrame>> {
    read_optional(input, INIT_LIMIT).await
}

/// An EOF between messages tells the worker its parent disconnected.
pub async fn read_host_frame(
    input: &mut (impl AsyncRead + Unpin),
) -> io::Result<Option<HostFrame>> {
    read_optional(input, FRAME_LIMIT).await
}

async fn read_optional<T: DeserializeOwned>(
    input: &mut (impl AsyncRead + Unpin),
    limit: usize,
) -> io::Result<Option<T>> {
    let mut header = [0; 4];
    let read = input.read(&mut header).await?;
    if read == 0 {
        return Ok(None);
    }
    input.read_exact(&mut header[read..]).await?;
    let size = u32::from_be_bytes(header) as usize;
    if size == 0 || size > limit {
        return Err(invalid_frame());
    }
    let mut body = vec![0; size];
    input.read_exact(&mut body).await?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|_| invalid_frame())
}

pub trait Frame: Serialize {
    fn max_size(&self) -> usize;
}

impl Frame for HostFrame {
    fn max_size(&self) -> usize {
        match self {
            Self::Init { .. } | Self::Validate { .. } => INIT_LIMIT,
            _ => FRAME_LIMIT,
        }
    }
}

impl Frame for WorkerFrame {
    fn max_size(&self) -> usize {
        FRAME_LIMIT
    }
}

struct Packet {
    bytes: Vec<u8>,
    remaining: usize,
}

impl io::Write for Packet {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.remaining = self
            .remaining
            .checked_sub(buf.len())
            .ok_or_else(invalid_frame)?;
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Serialize within the budget before touching the pipe. An oversize local
/// request can be rejected without corrupting the stream for concurrent calls.
pub async fn write_frame(
    output: &mut (impl AsyncWrite + Unpin),
    value: &impl Frame,
) -> io::Result<()> {
    let mut packet = Packet {
        bytes: vec![0; 4],
        remaining: value.max_size(),
    };
    serde_json::to_writer(&mut packet, value).map_err(|_| invalid_frame())?;
    let size = u32::try_from(packet.bytes.len() - 4).map_err(|_| invalid_frame())?;
    packet.bytes[..4].copy_from_slice(&size.to_be_bytes());
    output.write_all(&packet.bytes).await?;
    output.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn module_encoding_round_trips_binary_data_and_rejects_invalid_base64() {
        let bytes = b"\0asm\x01\x00\xfe\xff";
        let encoded = encode_wasm(bytes).unwrap();
        assert_eq!(decode_wasm(&encoded).unwrap().as_slice(), bytes);
        assert!(decode_wasm("not base64").is_err());
    }

    #[tokio::test]
    async fn run_frames_keep_message_boundaries_and_clean_eof() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &HostFrame::Cancel { id: 23 })
            .await
            .unwrap();
        write_frame(&mut bytes, &HostFrame::Shutdown).await.unwrap();
        let mut reader = bytes.as_slice();
        assert!(matches!(
            read_host_frame(&mut reader).await.unwrap(),
            Some(HostFrame::Cancel { id: 23 })
        ));
        assert!(matches!(
            read_host_frame(&mut reader).await.unwrap(),
            Some(HostFrame::Shutdown)
        ));
        assert!(read_host_frame(&mut reader).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn frame_limits_reject_bad_headers_truncation_and_unknown_fields() {
        for size in [0, (FRAME_LIMIT + 1) as u32] {
            let header = size.to_be_bytes();
            let e = read_frame::<HostFrame>(&mut &header[..]).await.unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        }
        let short = [0, 0, 0, 5, 42];
        let e = read_frame::<HostFrame>(&mut &short[..]).await.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
        assert!(serde_json::from_value::<HostCall>(json!({
            "events_request": {"topic": "read", "payload": {}, "tenant_id": "forged"}
        }))
        .is_err());
        let mut output = Vec::new();
        let frame = WorkerFrame::Response {
            id: 1,
            result: Ok(Value::String("a".repeat(FRAME_LIMIT))),
        };
        assert!(write_frame(&mut output, &frame).await.is_err());
        assert!(output.is_empty());
    }
}
