//! Strictly read-only SQLite file preflight (`?immutable=1` + pure read-only
//! `-wal` frame scanner) and fail-closed `sqlite_master` compatibility checks.
//!
//! Guarantees zero byte mutation and zero `-wal` / `-shm` sidecar creation when
//! rejecting foreign, corrupt, or unsupported-version databases.

use std::ffi::OsString;
use std::io::{BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};

use agistack_core::ports::{CoreError, CoreResult};
use rusqlite::{Connection, OpenFlags};

use crate::schema::{AGISTACK_APPLICATION_ID, CURRENT_SCHEMA_VERSION};

const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";
const WAL_MAGIC_LE: u32 = 0x377f_0682;
const WAL_MAGIC_BE: u32 = 0x377f_0683;

const KNOWN_AGI_TABLES: &[&str] = &[
    "session_headers",
    "session_segments",
    "session_segment_paths",
    "segment_events",
    "session_events_fts",
    "spill_blobs",
    "memories",
    "memory_vectors",
    "graph_entities",
    "graph_relationships",
    "schedules",
    "attachments",
    "runtime_settings",
    "session_plans",
    "session_todos",
    "session_deliverables",
    "session_goals",
    "workflow_definitions",
    "workflow_runs",
    "audit_events",
    "projection_checkpoints",
];

#[derive(Debug, Clone, Copy)]
pub(crate) struct DbInspection {
    pub(crate) app_id: u32,
    pub(crate) user_version: i64,
    pub(crate) table_count: usize,
}

fn sibling_path(path: &Path, suffix: &str) -> PathBuf {
    let mut os: OsString = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn percent_encode_uri_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() + 16);
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn sqlite_immutable_uri(path: &Path) -> CoreResult<String> {
    let abs = if path.is_relative() {
        std::env::current_dir()
            .map_err(|e| CoreError::Storage(format!("resolve sqlite path cwd: {e}")))?
            .join(path)
    } else {
        path.to_path_buf()
    };

    #[cfg(unix)]
    let encoded = {
        use std::os::unix::ffi::OsStrExt;
        percent_encode_uri_bytes(abs.as_os_str().as_bytes())
    };
    #[cfg(not(unix))]
    let encoded = {
        let normalized = abs.to_string_lossy().replace('\\', "/");
        let prefixed = if normalized.starts_with('/') {
            normalized
        } else {
            format!("/{normalized}")
        };
        percent_encode_uri_bytes(prefixed.as_bytes())
    };

    Ok(format!("file://{encoded}?immutable=1"))
}

fn validate_header_fields(app_id: u32, user_version: i64, source: &str) -> CoreResult<()> {
    if app_id != 0 && app_id != AGISTACK_APPLICATION_ID {
        return Err(CoreError::Storage(format!(
            "incompatible foreign SQLite database ({source}): unexpected application_id 0x{app_id:08X} (expected 0x{AGISTACK_APPLICATION_ID:08X})"
        )));
    }
    if !(0..=CURRENT_SCHEMA_VERSION).contains(&user_version) {
        return Err(CoreError::Storage(format!(
            "incompatible SQLite database ({source}): unsupported user_version {user_version} (max supported {CURRENT_SCHEMA_VERSION})"
        )));
    }
    Ok(())
}

fn preflight_raw_header(path: &Path) -> CoreResult<(u32, i64)> {
    let mut file = std::fs::File::open(path)
        .map_err(|e| CoreError::Storage(format!("read sqlite header: {e}")))?;
    let mut hdr = [0u8; 100];
    let mut filled = 0usize;
    while filled < hdr.len() {
        match file.read(&mut hdr[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) => return Err(CoreError::Storage(format!("read sqlite header: {e}"))),
        }
    }
    if filled < hdr.len() || &hdr[0..16] != SQLITE_HEADER_MAGIC {
        return Err(CoreError::Storage(
            "incompatible foreign SQLite database: file is not a valid SQLite 3 database".into(),
        ));
    }
    let header_app_id = u32::from_be_bytes([hdr[68], hdr[69], hdr[70], hdr[71]]);
    let header_user_version = i64::from(i32::from_be_bytes([hdr[60], hdr[61], hdr[62], hdr[63]]));
    validate_header_fields(header_app_id, header_user_version, "header")?;
    Ok((header_app_id, header_user_version))
}

fn wal_checksum(data: &[u8], big_endian_words: bool, init: (u32, u32)) -> (u32, u32) {
    let (mut s0, mut s1) = init;
    for chunk in data.chunks_exact(8) {
        let (x0, x1) = if big_endian_words {
            (
                u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
                u32::from_be_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
            )
        } else {
            (
                u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
                u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
            )
        };
        s0 = s0.wrapping_add(x0).wrapping_add(s1);
        s1 = s1.wrapping_add(x1).wrapping_add(s0);
    }
    (s0, s1)
}

/// Pure read-only binary scan of `<path>-wal` that validates any committed
/// `page_number == 1` header fields (`application_id`, `user_version`) without
/// opening or creating `-shm`.
fn preflight_wal_file(wal_path: &Path) -> CoreResult<Option<(u32, i64)>> {
    let file = std::fs::File::open(wal_path)
        .map_err(|e| CoreError::Storage(format!("read sqlite wal file: {e}")))?;
    let mut reader = BufReader::new(file);
    let mut hdr = [0u8; 32];
    if let Err(err) = reader.read_exact(&mut hdr) {
        if err.kind() == ErrorKind::UnexpectedEof {
            return Ok(None);
        }
        return Err(CoreError::Storage(format!("read sqlite wal header: {err}")));
    }

    let magic = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let big_endian_words = match magic {
        WAL_MAGIC_LE => false,
        WAL_MAGIC_BE => true,
        _ => return Ok(None),
    };

    let expected_hdr_cksum = (
        u32::from_be_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]),
        u32::from_be_bytes([hdr[28], hdr[29], hdr[30], hdr[31]]),
    );
    let calc_hdr_cksum = wal_checksum(&hdr[0..24], big_endian_words, (0, 0));
    if calc_hdr_cksum != expected_hdr_cksum {
        return Ok(None);
    }

    let raw_page_size = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
    let page_size = if raw_page_size == 1 {
        65_536usize
    } else {
        raw_page_size as usize
    };
    if !(512..=65_536).contains(&page_size) || !page_size.is_power_of_two() {
        return Err(CoreError::Storage(format!(
            "incompatible SQLite WAL file: invalid page size {raw_page_size}"
        )));
    }

    let header_salt = &hdr[16..24];
    let mut running_cksum = calc_hdr_cksum;
    let mut frame = vec![0u8; 24 + page_size];
    let mut pending_page1: Option<(u32, i64, bool)> = None;
    let mut committed_page1: Option<(u32, i64, bool)> = None;

    loop {
        match reader.read_exact(&mut frame) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::UnexpectedEof => break,
            Err(err) => {
                return Err(CoreError::Storage(format!("read sqlite wal frame: {err}")));
            }
        }
        if &frame[8..16] != header_salt {
            break;
        }
        let c1 = wal_checksum(&frame[0..8], big_endian_words, running_cksum);
        let c2 = wal_checksum(&frame[24..], big_endian_words, c1);
        let expected_frame_cksum = (
            u32::from_be_bytes([frame[16], frame[17], frame[18], frame[19]]),
            u32::from_be_bytes([frame[20], frame[21], frame[22], frame[23]]),
        );
        if c2 != expected_frame_cksum {
            break;
        }
        running_cksum = c2;

        let page_number = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]);
        let db_size_after_commit = u32::from_be_bytes([frame[4], frame[5], frame[6], frame[7]]);
        if page_number == 1 {
            let payload = &frame[24..];
            let magic_ok = &payload[0..16] == SQLITE_HEADER_MAGIC;
            let app_id = u32::from_be_bytes([payload[68], payload[69], payload[70], payload[71]]);
            let user_version = i64::from(i32::from_be_bytes([
                payload[60],
                payload[61],
                payload[62],
                payload[63],
            ]));
            pending_page1 = Some((app_id, user_version, magic_ok));
        }
        if db_size_after_commit > 0 {
            if let Some(p1) = pending_page1.take() {
                committed_page1 = Some(p1);
            }
        }
    }

    if let Some((wal_app_id, wal_user_version, magic_ok)) = committed_page1 {
        if !magic_ok {
            return Err(CoreError::Storage(
                "incompatible foreign SQLite database (wal): page 1 does not carry SQLite 3 magic"
                    .into(),
            ));
        }
        validate_header_fields(wal_app_id, wal_user_version, "wal")?;
        return Ok(Some((wal_app_id, wal_user_version)));
    }
    Ok(None)
}

fn open_read_only_and_validate(path: &Path) -> CoreResult<DbInspection> {
    let ro_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let ro_conn = Connection::open_with_flags(path, ro_flags).map_err(|e| {
        CoreError::Storage(format!(
            "incompatible foreign SQLite database: read-only preflight failed: {e}"
        ))
    })?;
    validate_existing_db(&ro_conn)
}

fn open_immutable_and_validate(path: &Path) -> CoreResult<DbInspection> {
    let imm_uri = sqlite_immutable_uri(path)?;
    let imm_flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_URI;
    let imm_conn = Connection::open_with_flags(&imm_uri, imm_flags).map_err(|e| {
        CoreError::Storage(format!(
            "incompatible foreign SQLite database: read-only preflight failed: {e}"
        ))
    })?;
    validate_existing_db(&imm_conn)
}

/// Strictly read-only preflight before opening any existing file-backed SQLite
/// database read-write. Guarantees zero byte mutation and zero `-wal` / `-shm`
/// sidecars when rejecting foreign or incompatible databases.
pub(crate) fn preflight_file(path: &Path) -> CoreResult<()> {
    if !path.exists() {
        return Ok(());
    }
    let meta = std::fs::metadata(path)
        .map_err(|e| CoreError::Storage(format!("stat sqlite database: {e}")))?;
    let wal_path = sibling_path(path, "-wal");
    let shm_path = sibling_path(path, "-shm");
    let has_active_wal = std::fs::metadata(&wal_path).is_ok_and(|m| m.len() > 0);
    let has_shm = std::fs::metadata(&shm_path).is_ok();

    if meta.len() == 0 {
        if !has_active_wal {
            return Ok(());
        }
        let wal_p1 = preflight_wal_file(&wal_path)?;
        if has_shm {
            let _ = open_read_only_and_validate(path)?;
            return Ok(());
        }
        if wal_p1.is_some_and(|(app_id, _)| app_id == AGISTACK_APPLICATION_ID) {
            return Ok(());
        }
        return Err(CoreError::Storage(
            "incompatible foreign SQLite database (application_id=0): uncheckpointed WAL without -shm on empty base file"
                .into(),
        ));
    }

    let (header_app_id, _) = preflight_raw_header(path)?;

    if !has_active_wal {
        // Rollback-journal DBs and cleanly closed WAL-mode DBs are inspected via
        // `?immutable=1` so rejection never creates `-wal` or `-shm`.
        let _ = open_immutable_and_validate(path)?;
        return Ok(());
    }

    // Active non-empty `-wal`: validate committed page-1 metadata without touching `-shm`.
    let wal_page1 = preflight_wal_file(&wal_path)?;

    if has_shm {
        // `-shm` already exists on disk, so a normal read-only open uses proper
        // SQLite WAL locking, validates the WAL-merged schema, creates zero new
        // sidecars, and never runs `?immutable=1` against a live WAL+SHM DB.
        let _ = open_read_only_and_validate(path)?;
        return Ok(());
    }

    // Dirty uncheckpointed WAL with no `-shm`: check effective application_id first.
    let effective_app_id = wal_page1.map(|(app_id, _)| app_id).unwrap_or(header_app_id);
    if effective_app_id == AGISTACK_APPLICATION_ID {
        // Both base header and committed WAL page 1 passed `validate_header_fields`
        // and carry `AGISTACK_APPLICATION_ID`. Defer full `sqlite_master` validation
        // to `init_schema(&mut writer)` after WAL recovery so mid-checkpoint crashed
        // AGI v5 DBs (whose multi-page `sqlite_master` leaf pages remain only in
        // `-wal`) recover cleanly instead of failing `?immutable=1`.
        return Ok(());
    }

    // Legacy or foreign `application_id == 0` DB with dirty WAL and no `-shm`:
    // inspect base `.db` via `?immutable=1` without creating `-shm`, and require
    // verified AGI tables in the base file before permitting RW recovery.
    let base_inspected = open_immutable_and_validate(path)?;
    if base_inspected.table_count == 0 {
        return Err(CoreError::Storage(
            "incompatible foreign SQLite database (application_id=0): uncheckpointed WAL without -shm and no verified AGI tables in base file"
                .into(),
        ));
    }

    Ok(())
}

/// Fail-closed validation of `application_id`, `user_version`, and `sqlite_master`
/// objects before any write PRAGMA or migration executes.
pub(crate) fn validate_existing_db(conn: &Connection) -> CoreResult<DbInspection> {
    conn.execute_batch("PRAGMA busy_timeout = 5000;")
        .map_err(|e| CoreError::Storage(format!("configure sqlite busy_timeout: {e}")))?;

    let raw_app_id: i64 = conn
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .map_err(|e| {
            CoreError::Storage(format!(
                "incompatible foreign SQLite database: failed to read application_id: {e}"
            ))
        })?;
    let app_id = (raw_app_id as i32) as u32;
    let user_version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| CoreError::Storage(format!("read sqlite user_version: {e}")))?;

    validate_header_fields(app_id, user_version, "pragma")?;

    let mut stmt = conn
        .prepare(
            r#"SELECT type, name FROM sqlite_master WHERE name NOT LIKE 'sqlite\_%' ESCAPE '\'"#,
        )
        .map_err(|e| CoreError::Storage(format!("inspect sqlite_master: {e}")))?;
    let objects: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| CoreError::Storage(format!("inspect sqlite_master: {e}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| CoreError::Storage(format!("inspect sqlite_master: {e}")))?;

    let mut tables = Vec::new();
    let mut non_tables = Vec::new();
    for (obj_type, name) in objects {
        if obj_type == "table" {
            tables.push(name);
        } else {
            non_tables.push((obj_type, name));
        }
    }
    let has_session_headers = tables.iter().any(|name| name == "session_headers");

    if app_id == 0 {
        if tables.is_empty() {
            if user_version != 0 {
                return Err(CoreError::Storage(format!(
                    "incompatible foreign SQLite database (application_id=0): non-zero user_version {user_version} on database with no tables"
                )));
            }
            if !non_tables.is_empty() {
                let summary: Vec<String> =
                    non_tables.iter().map(|(t, n)| format!("{t}:{n}")).collect();
                return Err(CoreError::Storage(format!(
                    "incompatible foreign SQLite database (application_id=0): unrecognized non-table objects: {}",
                    summary.join(", ")
                )));
            }
        } else {
            let unknown: Vec<&str> = tables
                .iter()
                .map(String::as_str)
                .filter(|name| {
                    !KNOWN_AGI_TABLES.contains(name) && !name.starts_with("session_events_fts_")
                })
                .collect();
            let foreign_vt: Vec<String> = non_tables
                .iter()
                .filter(|(t, _)| t == "view" || t == "trigger")
                .map(|(t, n)| format!("{t}:{n}"))
                .collect();
            if !unknown.is_empty() || !has_session_headers || !foreign_vt.is_empty() {
                let detail = if !unknown.is_empty() {
                    format!("unrecognized non-AGI tables: {}", unknown.join(", "))
                } else if !foreign_vt.is_empty() {
                    format!(
                        "unrecognized non-AGI views/triggers: {}",
                        foreign_vt.join(", ")
                    )
                } else {
                    "missing required AGI Stack table session_headers".to_string()
                };
                return Err(CoreError::Storage(format!(
                    "incompatible foreign SQLite database (application_id=0): {detail}"
                )));
            }
        }
    }

    if user_version == CURRENT_SCHEMA_VERSION && !has_session_headers {
        return Err(CoreError::Storage(format!(
            "incompatible SQLite database (user_version={CURRENT_SCHEMA_VERSION}): missing required table session_headers"
        )));
    }

    Ok(DbInspection {
        app_id,
        user_version,
        table_count: tables.len(),
    })
}
