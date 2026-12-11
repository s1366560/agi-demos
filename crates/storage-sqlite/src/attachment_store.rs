//! Strictly local content-addressed attachment store (`data_dir/blobs/<sha256>`)
//! indexed in SQLite — zero S3 or MinIO dependency.

use std::path::{Path, PathBuf};

use agistack_core::ports::{CoreError, CoreResult};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::pool::SqliteDb;

pub const MAX_ATTACHMENT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAttachment {
    pub id: String,
    pub session_id: String,
    pub filename: String,
    pub mime_type: String,
    pub byte_size: u64,
    pub sha256: String,
    pub blob_path: String,
    pub created_at_ms: i64,
}

#[derive(Clone)]
pub struct SqliteAttachmentStore {
    db: SqliteDb,
    blobs_dir: PathBuf,
}

impl SqliteAttachmentStore {
    pub(crate) fn from_db(db: SqliteDb, blobs_dir: PathBuf) -> Self {
        Self { db, blobs_dir }
    }

    pub fn blobs_dir(&self) -> &Path {
        &self.blobs_dir
    }

    /// Persist bytes content-addressed under `blobs_dir/<sha256>` and index in SQLite.
    ///
    /// Hashing and temp-file write happen outside the writer lock; the final
    /// `exists() + rename() + INSERT INTO attachments` sequence executes inside
    /// `write_sync` so concurrent `delete_session` blob GC cannot race with uploads.
    pub fn save_bytes(
        &self,
        session_id: &str,
        filename: &str,
        mime_type: &str,
        bytes: &[u8],
        now_ms: i64,
    ) -> CoreResult<StoredAttachment> {
        if bytes.is_empty() {
            return Err(CoreError::Plan("attachment cannot be empty".into()));
        }
        if bytes.len() > MAX_ATTACHMENT_BYTES {
            return Err(CoreError::Plan(format!(
                "attachment exceeds maximum size of {} bytes",
                MAX_ATTACHMENT_BYTES
            )));
        }

        let safe_name = sanitize_filename(filename);
        let mime = if mime_type.trim().is_empty() {
            "application/octet-stream".to_string()
        } else {
            mime_type.trim().to_string()
        };

        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let sha256 = hex::encode(hasher.finalize());

        std::fs::create_dir_all(&self.blobs_dir)
            .map_err(|e| CoreError::Storage(format!("create local blobs dir: {e}")))?;

        let blob_file = self.blobs_dir.join(&sha256);
        let tmp = self.blobs_dir.join(format!(".tmp-{}", Uuid::new_v4()));
        if let Err(e) = std::fs::write(&tmp, bytes) {
            let _ = std::fs::remove_file(&tmp);
            return Err(CoreError::Storage(format!("write attachment blob: {e}")));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }

        let record = StoredAttachment {
            id: format!("att-{}", &Uuid::new_v4().simple().to_string()[..16]),
            session_id: session_id.to_string(),
            filename: safe_name,
            mime_type: mime,
            byte_size: bytes.len() as u64,
            sha256,
            blob_path: blob_file.to_string_lossy().to_string(),
            created_at_ms: now_ms,
        };

        let write_result = self.db.write_sync(|conn| {
            let mut moved_new_blob = false;
            if !blob_file.exists() {
                std::fs::rename(&tmp, &blob_file)
                    .map_err(|e| CoreError::Storage(format!("commit attachment blob: {e}")))?;
                moved_new_blob = true;
            } else {
                let _ = std::fs::remove_file(&tmp);
            }

            if let Err(e) = conn.execute(
                "INSERT INTO attachments
                    (id, session_id, filename, mime_type, byte_size, sha256, blob_path, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    record.id,
                    record.session_id,
                    record.filename,
                    record.mime_type,
                    record.byte_size as i64,
                    record.sha256,
                    record.blob_path,
                    record.created_at_ms,
                ],
            ) {
                if moved_new_blob {
                    let ref_exists: bool = conn
                        .query_row(
                            "SELECT 1 FROM attachments WHERE sha256 = ?1 LIMIT 1",
                            params![&record.sha256],
                            |_| Ok(()),
                        )
                        .optional()
                        .ok()
                        .flatten()
                        .is_some();
                    if !ref_exists {
                        let _ = std::fs::remove_file(&blob_file);
                    }
                }
                return Err(CoreError::Storage(format!(
                    "insert attachment metadata: {e}"
                )));
            }
            Ok(())
        });

        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }

        Ok(record)
    }

    pub fn get_meta(&self, id: &str) -> CoreResult<Option<StoredAttachment>> {
        self.db.read_sync(|conn| {
            conn.query_row(
                "SELECT id, session_id, filename, mime_type, byte_size, sha256, blob_path, created_at_ms
                 FROM attachments WHERE id = ?1",
                params![id],
                |r| {
                    Ok(StoredAttachment {
                        id: r.get(0)?,
                        session_id: r.get(1)?,
                        filename: r.get(2)?,
                        mime_type: r.get(3)?,
                        byte_size: r.get::<_, i64>(4)? as u64,
                        sha256: r.get(5)?,
                        blob_path: r.get(6)?,
                        created_at_ms: r.get(7)?,
                    })
                },
            )
            .optional()
            .map_err(|e| CoreError::Storage(format!("get attachment metadata: {e}")))
        })
    }

    pub fn read_bytes(&self, id: &str) -> CoreResult<Option<(StoredAttachment, Vec<u8>)>> {
        let Some(meta) = self.get_meta(id)? else {
            return Ok(None);
        };
        let bytes = std::fs::read(&meta.blob_path)
            .map_err(|e| CoreError::Storage(format!("read local attachment blob: {e}")))?;
        Ok(Some((meta, bytes)))
    }

    pub fn list_for_session(&self, session_id: &str) -> CoreResult<Vec<StoredAttachment>> {
        self.db.read_sync(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, session_id, filename, mime_type, byte_size, sha256, blob_path, created_at_ms
                     FROM attachments
                     WHERE session_id = ?1
                     ORDER BY created_at_ms DESC, id ASC",
                )
                .map_err(|e| CoreError::Storage(format!("prepare list attachments: {e}")))?;
            let rows = stmt
                .query_map(params![session_id], |r| {
                    Ok(StoredAttachment {
                        id: r.get(0)?,
                        session_id: r.get(1)?,
                        filename: r.get(2)?,
                        mime_type: r.get(3)?,
                        byte_size: r.get::<_, i64>(4)? as u64,
                        sha256: r.get(5)?,
                        blob_path: r.get(6)?,
                        created_at_ms: r.get(7)?,
                    })
                })
                .map_err(|e| CoreError::Storage(format!("query attachments: {e}")))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::Storage(format!("decode attachments: {e}")))?;
            Ok(rows)
        })
    }

    /// Authoritative local check for `ImageOffloadAuthority`: verifies the media
    /// belongs to `session_id` and its local content-addressed blob exists on disk.
    pub fn exists_for_session(&self, session_id: &str, media_id: &str) -> CoreResult<bool> {
        let Some(meta) = self.get_meta(media_id)? else {
            return Ok(false);
        };
        Ok(meta.session_id == session_id && Path::new(&meta.blob_path).is_file())
    }
}

fn sanitize_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("attachment.bin");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "attachment.bin".to_string()
    } else {
        trimmed.chars().take(128).collect()
    }
}
