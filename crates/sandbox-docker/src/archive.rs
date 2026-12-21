//! Bounded Docker tar-archive streaming file upload/download replacing `AGISTACK_B64` env hacks.

use std::io::Read;

use agistack_core::ports::{CoreError, CoreResult};
use bollard::container::{DownloadFromContainerOptions, UploadToContainerOptions};
use futures::StreamExt;
use tar::{Archive, Builder, EntryType, Header};

use crate::{gerr, is_status, DockerContainerRuntime};

/// Maximum single-file archive payload size (32 MiB).
pub const DEFAULT_MAX_ARCHIVE_FILE_BYTES: usize = 32 * 1024 * 1024;

const TAR_OVERHEAD_ALLOWANCE: usize = 64 * 1024;

fn validate_relative_tar_path(rel_path: &str) -> CoreResult<Vec<String>> {
    if rel_path.is_empty() {
        return Err(CoreError::Container(
            "archive relative path must not be empty".into(),
        ));
    }
    if rel_path.starts_with('/') {
        return Err(CoreError::Container(
            "archive relative path must not be absolute".into(),
        ));
    }
    if rel_path.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f) {
        return Err(CoreError::Container(
            "archive relative path contains invalid control bytes".into(),
        ));
    }
    let mut parts = Vec::new();
    for seg in rel_path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(CoreError::Container(format!(
                "archive relative path '{rel_path}' contains forbidden segment '{seg}'"
            )));
        }
        parts.push(seg.to_string());
    }
    if parts.is_empty() {
        return Err(CoreError::Container(
            "archive relative path must contain a filename".into(),
        ));
    }
    Ok(parts)
}

/// Pack a single file (plus intermediate parent directory entries) into a GNU tar archive.
pub fn pack_single_file_tar(rel_path: &str, content: &[u8]) -> CoreResult<Vec<u8>> {
    let parts = validate_relative_tar_path(rel_path)?;
    let mut builder = Builder::new(Vec::new());

    if parts.len() > 1 {
        let mut dir_path = String::new();
        for seg in &parts[..parts.len() - 1] {
            if !dir_path.is_empty() {
                dir_path.push('/');
            }
            dir_path.push_str(seg);
            let mut header = Header::new_gnu();
            header.set_entry_type(EntryType::Directory);
            header.set_mode(0o755);
            header.set_size(0);
            header.set_mtime(0);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("{dir_path}/"), std::io::empty())
                .map_err(gerr)?;
        }
    }

    let normalized = parts.join("/");
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::Regular);
    header.set_mode(0o644);
    header.set_size(content.len() as u64);
    header.set_mtime(0);
    header.set_cksum();
    builder
        .append_data(&mut header, &normalized, content)
        .map_err(gerr)?;
    builder.into_inner().map_err(gerr)
}

/// Unpack a single regular file from a tar archive, rejecting symlinks/hardlinks/oversized entries.
pub fn unpack_single_file_tar(tar_bytes: &[u8], max_bytes: usize) -> CoreResult<Vec<u8>> {
    let mut archive = Archive::new(tar_bytes);
    let entries = archive.entries().map_err(gerr)?;
    for entry_res in entries {
        let entry = entry_res.map_err(gerr)?;
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            continue;
        }
        if !kind.is_file() {
            return Err(CoreError::Container(format!(
                "refusing non-regular tar entry type {kind:?}"
            )));
        }
        let declared_size = entry.size();
        if declared_size > max_bytes as u64 {
            return Err(CoreError::Container(format!(
                "tar entry size {declared_size} exceeds maximum {max_bytes} bytes"
            )));
        }
        let mut out = Vec::with_capacity((declared_size as usize).min(max_bytes));
        entry
            .take((max_bytes as u64).saturating_add(1))
            .read_to_end(&mut out)
            .map_err(gerr)?;
        if out.len() > max_bytes {
            return Err(CoreError::Container(format!(
                "tar entry payload exceeded maximum {max_bytes} bytes"
            )));
        }
        return Ok(out);
    }
    Err(CoreError::Container(
        "tar archive contained no regular file entry".into(),
    ))
}

impl DockerContainerRuntime {
    /// Upload a single file into a container using Docker's streaming tar archive API.
    pub async fn upload_file_to_container(
        &self,
        container_id: &str,
        base_dir: &str,
        rel_path: &str,
        content: &[u8],
    ) -> CoreResult<()> {
        if content.len() > DEFAULT_MAX_ARCHIVE_FILE_BYTES {
            return Err(CoreError::Container(format!(
                "upload payload size {} exceeds limit {}",
                content.len(),
                DEFAULT_MAX_ARCHIVE_FILE_BYTES
            )));
        }
        let tar_bytes = pack_single_file_tar(rel_path, content)?;
        self.docker
            .upload_to_container(
                container_id,
                Some(UploadToContainerOptions {
                    path: base_dir,
                    no_overwrite_dir_non_dir: "false",
                }),
                tar_bytes.into(),
            )
            .await
            .map_err(gerr)
    }

    /// Download a single file from a container via Docker's streaming tar archive API.
    /// Returns `Ok(None)` when Docker reports HTTP 404 (path absent).
    pub async fn download_file_from_container(
        &self,
        container_id: &str,
        container_path: &str,
        max_bytes: usize,
    ) -> CoreResult<Option<Vec<u8>>> {
        let max_bytes = max_bytes.min(DEFAULT_MAX_ARCHIVE_FILE_BYTES);
        let wire_cap = max_bytes.saturating_add(TAR_OVERHEAD_ALLOWANCE);
        let mut stream = self.docker.download_from_container(
            container_id,
            Some(DownloadFromContainerOptions {
                path: container_path,
            }),
        );
        let mut tar_bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let data = match chunk {
                Ok(data) => data,
                Err(err) if tar_bytes.is_empty() && is_status(&err, 404) => return Ok(None),
                Err(err) => return Err(gerr(err)),
            };
            if tar_bytes.len().saturating_add(data.len()) > wire_cap {
                return Err(CoreError::Container(format!(
                    "downloaded archive exceeded maximum {max_bytes} bytes"
                )));
            }
            tar_bytes.extend_from_slice(&data);
        }
        if tar_bytes.is_empty() {
            return Ok(None);
        }
        unpack_single_file_tar(&tar_bytes, max_bytes).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tar_pack_unpack_roundtrip_nested_and_large_binary() {
        let mut payload = vec![0u8; 512 * 1024];
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte = ((i * 31) % 251) as u8;
        }
        let packed = pack_single_file_tar("sub/dir/blob.bin", &payload).unwrap();
        let unpacked = unpack_single_file_tar(&packed, DEFAULT_MAX_ARCHIVE_FILE_BYTES).unwrap();
        assert_eq!(unpacked, payload);
    }

    #[test]
    fn tar_rejects_traversal_and_symlinks_and_oversize() {
        for bad in ["../escape", "a/../b", "/abs/path", "", "a/\0b", "a/./b"] {
            assert!(
                pack_single_file_tar(bad, b"x").is_err(),
                "expected '{bad}' to be rejected"
            );
        }

        // Build a tar archive containing a symlink entry and ensure unpack rejects it.
        let mut builder = Builder::new(Vec::new());
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_cksum();
        builder
            .append_link(&mut header, "evil-link", "/etc/passwd")
            .unwrap();
        let symlink_tar = builder.into_inner().unwrap();
        let err = unpack_single_file_tar(&symlink_tar, 1024).unwrap_err();
        assert!(err.to_string().contains("non-regular"), "err={err}");

        // Reject file exceeding max_bytes.
        let packed = pack_single_file_tar("big.txt", &[b'z'; 2048]).unwrap();
        let oversize_err = unpack_single_file_tar(&packed, 1024).unwrap_err();
        assert!(oversize_err.to_string().contains("exceeds maximum"));
    }
}
