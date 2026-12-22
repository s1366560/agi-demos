//! PostgreSQL `pg_dump`/`pg_restore` wrapper, `DATABASE_URL` credential handling,
//! and managed non-superuser TOC filtering.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use tokio::process::Command;
use url::{Host, Url};
use zeroize::Zeroize;

use super::manifest::redact_secrets;
use crate::builders::{
    ENV_BACKUP_S3_ACCESS_KEY, ENV_BACKUP_S3_SECRET_KEY, ENV_BACKUP_S3_SESSION_TOKEN,
    ENV_DATABASE_URL, ENV_SOURCE_S3_ACCESS_KEY, ENV_SOURCE_S3_SECRET_KEY,
    ENV_SOURCE_S3_SESSION_TOKEN, ENV_VAULT_MASTER_KEY,
};

const DEFAULT_PG_PORT: u16 = 5432;
const MAX_STDERR_SNIPPET_BYTES: usize = 1024;
static PGPASS_SEQ: AtomicU64 = AtomicU64::new(1);

const SENSITIVE_SUBPROCESS_ENVS: &[&str] = &[
    ENV_DATABASE_URL,
    "PGPASSWORD",
    "PGPASSFILE",
    "PGHOST",
    "PGPORT",
    "PGUSER",
    "PGDATABASE",
    "PGSSLMODE",
    "PGSSLROOTCERT",
    "PGSSLCERT",
    "PGSSLKEY",
    "PGCONNECT_TIMEOUT",
    "PGAPPNAME",
    ENV_VAULT_MASTER_KEY,
    ENV_SOURCE_S3_ACCESS_KEY,
    ENV_SOURCE_S3_SECRET_KEY,
    ENV_SOURCE_S3_SESSION_TOKEN,
    ENV_BACKUP_S3_ACCESS_KEY,
    ENV_BACKUP_S3_SECRET_KEY,
    ENV_BACKUP_S3_SESSION_TOKEN,
];

/// Parsed PostgreSQL connection parameters derived strictly from `DATABASE_URL`.
///
/// Never exposes passwords in [`fmt::Debug`] and zeroizes password bytes on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct PgConnectionConfig {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub password: Option<String>,
    pub sslmode: Option<String>,
    pub sslrootcert: Option<String>,
    pub sslcert: Option<String>,
    pub sslkey: Option<String>,
    pub connect_timeout: Option<String>,
    pub application_name: Option<String>,
}

impl Drop for PgConnectionConfig {
    fn drop(&mut self) {
        if let Some(ref mut pw) = self.password {
            pw.zeroize();
        }
    }
}

impl fmt::Debug for PgConnectionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgConnectionConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field("sslmode", &self.sslmode)
            .finish()
    }
}

fn reject_control_chars(value: &str, field: &str) -> Result<(), String> {
    if value.chars().any(char::is_control) {
        return Err(format!(
            "DATABASE_URL {field} must not contain control characters"
        ));
    }
    Ok(())
}

fn percent_decode_str(raw: &str, field: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            if idx + 2 >= bytes.len() {
                return Err(format!("DATABASE_URL {field} has truncated percent-escape"));
            }
            let hi = decode_hex_nibble(bytes[idx + 1])
                .ok_or_else(|| format!("DATABASE_URL {field} has invalid percent-escape"))?;
            let lo = decode_hex_nibble(bytes[idx + 2])
                .ok_or_else(|| format!("DATABASE_URL {field} has invalid percent-escape"))?;
            decoded.push((hi << 4) | lo);
            idx += 3;
        } else {
            decoded.push(bytes[idx]);
            idx += 1;
        }
    }
    String::from_utf8(decoded).map_err(|err| {
        let mut invalid = err.into_bytes();
        invalid.zeroize();
        format!("DATABASE_URL {field} is not valid UTF-8")
    })
}

fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn escape_pgpass_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch == '\\' || ch == ':' {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

impl PgConnectionConfig {
    /// Parse a `postgres://` or `postgresql://` connection URL into discrete libpq fields.
    pub fn parse_database_url(raw_url: &str) -> Result<Self, String> {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Err("DATABASE_URL must be non-empty".into());
        }
        reject_control_chars(trimmed, "value")?;
        let parsed =
            Url::parse(trimmed).map_err(|_| "DATABASE_URL is not a valid URL".to_string())?;
        if !matches!(parsed.scheme(), "postgres" | "postgresql") {
            return Err("DATABASE_URL scheme must be postgres:// or postgresql://".into());
        }

        let mut query = BTreeMap::new();
        for (k, v) in parsed.query_pairs() {
            let val = v.into_owned();
            reject_control_chars(&val, &format!("query parameter '{k}'"))?;
            query.insert(k.into_owned(), val);
        }

        let host = match parsed.host() {
            Some(Host::Domain(domain)) => percent_decode_str(domain, "host")?,
            Some(Host::Ipv4(v4)) => v4.to_string(),
            Some(Host::Ipv6(v6)) => v6.to_string(),
            None => query
                .get("host")
                .filter(|s| !s.trim().is_empty())
                .cloned()
                .ok_or_else(|| "DATABASE_URL missing host".to_string())?,
        };
        if host.trim().is_empty() {
            return Err("DATABASE_URL host must be non-empty".into());
        }
        reject_control_chars(&host, "host")?;

        let port = match parsed.port() {
            Some(p) => p,
            None => match query.get("port") {
                Some(raw_port) => raw_port
                    .parse::<u16>()
                    .map_err(|_| "DATABASE_URL port must be a valid 16-bit integer".to_string())?,
                None => DEFAULT_PG_PORT,
            },
        };

        let user = if !parsed.username().is_empty() {
            percent_decode_str(parsed.username(), "user")?
        } else if let Some(u) = query.get("user").filter(|s| !s.is_empty()) {
            u.clone()
        } else {
            "postgres".to_string()
        };
        reject_control_chars(&user, "user")?;

        let password = match parsed.password() {
            Some(raw_pw) => {
                let decoded = percent_decode_str(raw_pw, "password")?;
                reject_control_chars(&decoded, "password")?;
                Some(decoded)
            }
            None => query.get("password").cloned(),
        };

        let path_db = parsed.path().trim_start_matches('/');
        let database = if !path_db.is_empty() {
            percent_decode_str(path_db, "database")?
        } else if let Some(db) = query.get("dbname").filter(|s| !s.is_empty()) {
            db.clone()
        } else {
            return Err("DATABASE_URL missing database name".into());
        };
        if database.is_empty()
            || database.starts_with('-')
            || database.contains('/')
            || database.contains('=')
            || database
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err("DATABASE_URL database name is invalid".into());
        }

        let opt_param = |key: &str| {
            query
                .get(key)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };

        Ok(Self {
            host,
            port,
            database,
            user,
            password,
            sslmode: opt_param("sslmode"),
            sslrootcert: opt_param("sslrootcert"),
            sslcert: opt_param("sslcert"),
            sslkey: opt_param("sslkey"),
            connect_timeout: opt_param("connect_timeout"),
            application_name: opt_param("application_name"),
        })
    }

    /// Format a single PostgreSQL `.pgpass` line (`host:port:database:user:password`) with
    /// standard libpq backslash escaping for `:` and `\`.
    pub fn format_pgpass_line(&self) -> Option<String> {
        let pw = self.password.as_deref()?;
        Some(format!(
            "{}:{}:{}:{}:{}",
            escape_pgpass_field(&self.host),
            self.port,
            escape_pgpass_field(&self.database),
            escape_pgpass_field(&self.user),
            escape_pgpass_field(pw),
        ))
    }
}

fn is_extension_toc_entry(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with(';') {
        return false;
    }
    let Some((dump_id, rest)) = trimmed.split_once(';') else {
        return false;
    };
    let dump_id = dump_id.trim();
    if dump_id.is_empty() || !dump_id.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let mut parts = rest.split_whitespace();
    let (_table_oid, _oid, Some(desc)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if desc == "EXTENSION" {
        return true;
    }
    if desc == "COMMENT" {
        return matches!(parts.next(), Some("EXTENSION"))
            || matches!(parts.next(), Some("EXTENSION"));
    }
    false
}

/// Filter `pg_restore --list` output to strip `EXTENSION` and `COMMENT` on `EXTENSION` entries
/// so restores succeed on managed non-superuser PostgreSQL (RDS, CloudNativePG, Cloud SQL).
pub fn filter_pg_restore_toc(toc_list: &str) -> String {
    let mut out = String::with_capacity(toc_list.len());
    for line in toc_list.lines() {
        if !is_extension_toc_entry(line) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// RAII handle for a mode-`0600` temporary `PGPASSFILE` that wipes and unlinks itself on drop.
struct PgPassGuard {
    path: PathBuf,
    written_len: usize,
}

impl PgPassGuard {
    fn create(scratch_dir: &Path, conn: &PgConnectionConfig) -> Result<Option<Self>, String> {
        let Some(mut line) = conn.format_pgpass_line() else {
            return Ok(None);
        };
        line.push('\n');
        let seq = PGPASS_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = scratch_dir.join(format!(".pgpass-{}-{seq}", std::process::id()));

        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }

        let mut file = opts
            .open(&path)
            .map_err(|err| format!("failed to create temporary PGPASSFILE: {err}"))?;
        let written_len = line.len();
        let write_res = file.write_all(line.as_bytes()).and_then(|()| file.flush());
        line.zeroize();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&path);
            return Err(format!("failed to write temporary PGPASSFILE: {err}"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(err) = fs::set_permissions(&path, fs::Permissions::from_mode(0o600)) {
                let _ = fs::remove_file(&path);
                return Err(format!(
                    "failed to chmod temporary PGPASSFILE to 0600: {err}"
                ));
            }
        }
        Ok(Some(Self { path, written_len }))
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PgPassGuard {
    fn drop(&mut self) {
        if let Ok(mut file) = OpenOptions::new().write(true).open(&self.path) {
            let zeros = vec![0u8; self.written_len.max(64)];
            let _ = file.write_all(&zeros);
            let _ = file.flush();
        }
        let _ = fs::remove_file(&self.path);
    }
}

fn clear_sensitive_env(cmd: &mut Command) {
    for key in SENSITIVE_SUBPROCESS_ENVS {
        cmd.env_remove(key);
    }
}

fn apply_pg_env(cmd: &mut Command, conn: &PgConnectionConfig, pgpass_path: Option<&Path>) {
    clear_sensitive_env(cmd);
    cmd.env("PGHOST", &conn.host)
        .env("PGPORT", conn.port.to_string())
        .env("PGUSER", &conn.user)
        .env("PGDATABASE", &conn.database);
    let optional_vars = [
        ("PGSSLMODE", conn.sslmode.as_deref()),
        ("PGSSLROOTCERT", conn.sslrootcert.as_deref()),
        ("PGSSLCERT", conn.sslcert.as_deref()),
        ("PGSSLKEY", conn.sslkey.as_deref()),
        ("PGCONNECT_TIMEOUT", conn.connect_timeout.as_deref()),
        ("PGAPPNAME", conn.application_name.as_deref()),
    ];
    for (key, value) in optional_vars {
        if let Some(v) = value {
            cmd.env(key, v);
        }
    }
    if let Some(path) = pgpass_path {
        cmd.env("PGPASSFILE", path);
    }
}

fn format_stderr_snippet(stderr: &[u8], conn: &PgConnectionConfig) -> String {
    let raw = String::from_utf8_lossy(stderr);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "no stderr output".to_string();
    }
    let secrets: Vec<&str> = conn.password.as_deref().into_iter().collect();
    let redacted = redact_secrets(trimmed, &secrets);
    if redacted.len() <= MAX_STDERR_SNIPPET_BYTES {
        return redacted;
    }
    let mut end = MAX_STDERR_SNIPPET_BYTES;
    while end > 0 && !redacted.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &redacted[..end])
}

/// Abstraction over PostgreSQL dump/restore CLI execution for deterministic testing.
#[async_trait]
pub trait PgToolRunner: Send + Sync {
    async fn dump(
        &self,
        conn: &PgConnectionConfig,
        dump_path: &Path,
        scratch_dir: &Path,
    ) -> Result<(), String>;

    async fn restore(
        &self,
        conn: &PgConnectionConfig,
        dump_path: &Path,
        scratch_dir: &Path,
    ) -> Result<(), String>;
}

/// Production [`PgToolRunner`] invoking `pg_dump`, `pg_restore`, and (when bridging a
/// PostgreSQL 17+ client to a pre-17 target server) `psql` with credentials passed
/// exclusively through environment variables and a mode-`0600` temporary `PGPASSFILE`.
#[derive(Clone, Debug)]
pub struct SystemPgTools {
    pub pg_dump_bin: PathBuf,
    pub pg_restore_bin: PathBuf,
    pub psql_bin: PathBuf,
}

impl Default for SystemPgTools {
    fn default() -> Self {
        Self {
            pg_dump_bin: PathBuf::from("pg_dump"),
            pg_restore_bin: PathBuf::from("pg_restore"),
            psql_bin: PathBuf::from("psql"),
        }
    }
}

impl SystemPgTools {
    async fn detect_pg_restore_major(&self) -> Option<u32> {
        let mut cmd = Command::new(&self.pg_restore_bin);
        clear_sensitive_env(&mut cmd);
        cmd.arg("--version");
        let output = cmd.output().await.ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        super::pg_compat::parse_pg_tool_major_version(&stdout)
    }

    async fn query_server_version_num(
        &self,
        conn: &PgConnectionConfig,
        pgpass_path: Option<&Path>,
    ) -> Result<u32, String> {
        let mut cmd = Command::new(&self.psql_bin);
        cmd.args([
            "--no-psqlrc",
            "--tuples-only",
            "--no-align",
            "--command",
            "SHOW server_version_num;",
        ])
        .arg(format!("--dbname={}", conn.database));
        apply_pg_env(&mut cmd, conn, pgpass_path);

        let output = cmd
            .output()
            .await
            .map_err(|err| format!("failed to execute psql server version check: {err}"))?;
        if !output.status.success() {
            return Err(format!(
                "psql server version check failed with status {}: {}",
                output.status,
                format_stderr_snippet(&output.stderr, conn)
            ));
        }
        let stdout = String::from_utf8(output.stdout)
            .map_err(|_| "psql server version check returned non-UTF-8 output".to_string())?;
        super::pg_compat::parse_server_version_num(&stdout)
    }

    async fn restore_via_filtered_psql(
        &self,
        conn: &PgConnectionConfig,
        dump_path: &Path,
        toc_path: &Path,
        pgpass_path: Option<&Path>,
        server_version_num: u32,
    ) -> Result<(), String> {
        use std::process::Stdio;
        use tokio::io::{AsyncRead, AsyncReadExt, BufReader, BufWriter};

        const MAX_CAPTURED_STDERR_BYTES: usize = 16 * 1024;

        async fn read_bounded_stderr<R: AsyncRead + Unpin>(mut reader: R) -> Vec<u8> {
            let mut captured = Vec::new();
            let mut scratch = [0u8; 4096];
            loop {
                match reader.read(&mut scratch).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let remaining = MAX_CAPTURED_STDERR_BYTES.saturating_sub(captured.len());
                        if remaining > 0 {
                            captured.extend_from_slice(&scratch[..n.min(remaining)]);
                        }
                    }
                }
            }
            captured
        }

        let mut use_list_arg = OsString::from("--use-list=");
        use_list_arg.push(toc_path.as_os_str());

        let mut restore_cmd = Command::new(&self.pg_restore_bin);
        clear_sensitive_env(&mut restore_cmd);
        restore_cmd
            .kill_on_drop(true)
            .args([
                "--clean",
                "--if-exists",
                "--no-owner",
                "--no-privileges",
                "--file=-",
            ])
            .arg(use_list_arg)
            .arg(dump_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut psql_cmd = Command::new(&self.psql_bin);
        psql_cmd
            .kill_on_drop(true)
            .args(["--no-psqlrc", "--set=ON_ERROR_STOP=1"])
            .arg(format!("--dbname={}", conn.database))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        apply_pg_env(&mut psql_cmd, conn, pgpass_path);

        let mut restore_child = restore_cmd
            .spawn()
            .map_err(|err| format!("failed to spawn pg_restore: {err}"))?;
        let mut psql_child = match psql_cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                let _ = restore_child.kill().await;
                let _ = restore_child.wait().await;
                return Err(format!(
                    "failed to spawn psql for compatible restore: {err}"
                ));
            }
        };

        let restore_stdout = restore_child
            .stdout
            .take()
            .ok_or_else(|| "pg_restore stdout pipe unavailable".to_string())?;
        let restore_stderr = restore_child
            .stderr
            .take()
            .ok_or_else(|| "pg_restore stderr pipe unavailable".to_string())?;
        let psql_stdin = psql_child
            .stdin
            .take()
            .ok_or_else(|| "psql stdin pipe unavailable".to_string())?;
        let psql_stderr = psql_child
            .stderr
            .take()
            .ok_or_else(|| "psql stderr pipe unavailable".to_string())?;

        let pump_fut = super::pg_compat::stream_filtered_sql(
            BufReader::new(restore_stdout),
            BufWriter::new(psql_stdin),
            server_version_num,
        );
        let read_restore_err = read_bounded_stderr(restore_stderr);
        let read_psql_err = read_bounded_stderr(psql_stderr);

        let (pump_res, restore_err_bytes, psql_err_bytes) =
            tokio::join!(pump_fut, read_restore_err, read_psql_err);

        let (restore_wait, psql_wait) = tokio::join!(restore_child.wait(), psql_child.wait());
        let psql_status =
            psql_wait.map_err(|err| format!("failed waiting for psql restore process: {err}"))?;
        let restore_status =
            restore_wait.map_err(|err| format!("failed waiting for pg_restore process: {err}"))?;

        if !psql_status.success() {
            let mut msg = format!(
                "psql restore failed with status {psql_status}: {}",
                format_stderr_snippet(&psql_err_bytes, conn)
            );
            if !restore_status.success() && !restore_err_bytes.is_empty() {
                msg.push_str(&format!(
                    "; pg_restore also exited {restore_status}: {}",
                    format_stderr_snippet(&restore_err_bytes, conn)
                ));
            }
            return Err(msg);
        }
        if !restore_status.success() {
            return Err(format!(
                "pg_restore failed with status {restore_status}: {}",
                format_stderr_snippet(&restore_err_bytes, conn)
            ));
        }
        let outcome = pump_res?;
        if outcome.broken_pipe {
            return Err(
                "psql closed stdin prematurely while streaming filtered pg_restore SQL".into(),
            );
        }
        Ok(())
    }
}

#[async_trait]
impl PgToolRunner for SystemPgTools {
    async fn dump(
        &self,
        conn: &PgConnectionConfig,
        dump_path: &Path,
        scratch_dir: &Path,
    ) -> Result<(), String> {
        let pgpass = PgPassGuard::create(scratch_dir, conn)?;
        let mut file_arg = OsString::from("--file=");
        file_arg.push(dump_path.as_os_str());

        let mut cmd = Command::new(&self.pg_dump_bin);
        cmd.args(["--format=custom", "--no-owner", "--no-privileges"])
            .arg(file_arg);
        apply_pg_env(&mut cmd, conn, pgpass.as_ref().map(PgPassGuard::path));

        let output = cmd
            .output()
            .await
            .map_err(|err| format!("failed to execute pg_dump: {err}"))?;
        drop(pgpass);

        if !output.status.success() {
            return Err(format!(
                "pg_dump failed with status {}: {}",
                output.status,
                format_stderr_snippet(&output.stderr, conn)
            ));
        }
        Ok(())
    }

    async fn restore(
        &self,
        conn: &PgConnectionConfig,
        dump_path: &Path,
        scratch_dir: &Path,
    ) -> Result<(), String> {
        let mut list_cmd = Command::new(&self.pg_restore_bin);
        clear_sensitive_env(&mut list_cmd);
        list_cmd.arg("--list").arg(dump_path);
        let list_output = list_cmd
            .output()
            .await
            .map_err(|err| format!("failed to execute pg_restore --list: {err}"))?;
        if !list_output.status.success() {
            return Err(format!(
                "pg_restore --list failed with status {}: {}",
                list_output.status,
                format_stderr_snippet(&list_output.stderr, conn)
            ));
        }

        let raw_toc = String::from_utf8(list_output.stdout)
            .map_err(|_| "pg_restore --list produced non-UTF-8 TOC output".to_string())?;
        let filtered_toc = filter_pg_restore_toc(&raw_toc);
        let toc_path = scratch_dir.join("restore.toc");
        fs::write(&toc_path, filtered_toc.as_bytes())
            .map_err(|err| format!("failed to write filtered pg_restore TOC: {err}"))?;

        let client_major = self.detect_pg_restore_major().await;
        let pgpass = PgPassGuard::create(scratch_dir, conn)?;
        let pgpass_path = pgpass.as_ref().map(PgPassGuard::path);

        if client_major.is_some_and(|m| m >= super::pg_compat::PG_TRANSACTION_TIMEOUT_CLIENT_MAJOR)
        {
            let server_version_num = self.query_server_version_num(conn, pgpass_path).await?;
            if super::pg_compat::needs_legacy_server_sql_filter(client_major, server_version_num) {
                let res = self
                    .restore_via_filtered_psql(
                        conn,
                        dump_path,
                        &toc_path,
                        pgpass_path,
                        server_version_num,
                    )
                    .await;
                drop(pgpass);
                return res;
            }
        }

        let mut use_list_arg = OsString::from("--use-list=");
        use_list_arg.push(toc_path.as_os_str());

        let mut restore_cmd = Command::new(&self.pg_restore_bin);
        restore_cmd
            .args([
                "--clean",
                "--if-exists",
                "--no-owner",
                "--no-privileges",
                "--exit-on-error",
            ])
            .arg(use_list_arg)
            .arg(format!("--dbname={}", conn.database))
            .arg(dump_path);
        apply_pg_env(&mut restore_cmd, conn, pgpass_path);

        let restore_output = restore_cmd
            .output()
            .await
            .map_err(|err| format!("failed to execute pg_restore: {err}"))?;
        drop(pgpass);

        if !restore_output.status.success() {
            return Err(format!(
                "pg_restore failed with status {}: {}",
                restore_output.status,
                format_stderr_snippet(&restore_output.stderr, conn)
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "pg_tools_tests.rs"]
mod tests;
