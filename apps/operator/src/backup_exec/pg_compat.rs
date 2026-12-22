//! PostgreSQL client/server major-version detection and streaming SQL compatibility
//! filter for restoring dumps produced by PostgreSQL 17+ clients into older servers
//! (such as PostgreSQL 16) while preserving fail-closed `ON_ERROR_STOP=1` execution.

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

/// Minimum PostgreSQL `server_version_num` that recognizes `SET transaction_timeout`.
pub const PG_TRANSACTION_TIMEOUT_MIN_VERSION_NUM: u32 = 170_000;

/// Minimum PostgreSQL client major version that unconditionally emits `SET transaction_timeout = 0;`.
pub const PG_TRANSACTION_TIMEOUT_CLIENT_MAJOR: u32 = 17;

/// Parse the major version integer from `pg_restore --version` / `pg_dump --version` output.
///
/// Examples:
/// - `pg_restore (PostgreSQL) 17.12 (Debian 17.12-0+deb13u1)` -> `Some(17)`
/// - `pg_restore (PostgreSQL) 16.16` -> `Some(16)`
/// - `pg_restore (PostgreSQL) 18beta1` -> `Some(18)`
pub fn parse_pg_tool_major_version(output: &str) -> Option<u32> {
    let first_line = output.lines().map(str::trim).find(|l| !l.is_empty())?;
    let candidate = if let Some((_, after_paren)) = first_line.split_once(')') {
        after_paren.split_whitespace().next()?
    } else {
        first_line
            .split_whitespace()
            .find(|tok| tok.as_bytes().first().is_some_and(u8::is_ascii_digit))?
    };
    let digits: String = candidate
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let major = digits.parse::<u32>().ok()?;
    (major > 0).then_some(major)
}

/// Parse PostgreSQL `SHOW server_version_num;` output (e.g. `160016` for 16.16, `170012` for 17.12).
pub fn parse_server_version_num(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    let num = trimmed
        .parse::<u32>()
        .map_err(|_| format!("invalid PostgreSQL server_version_num '{trimmed}'"))?;
    if num < 90_000 {
        return Err(format!(
            "unexpected PostgreSQL server_version_num '{trimmed}'"
        ));
    }
    Ok(num)
}

/// Return `true` when restoring with a PG 17+ `pg_restore` binary into a pre-17 target server,
/// requiring streaming SQL preamble filtering so `SET transaction_timeout = 0;` does not abort
/// strict fail-closed restore (`ON_ERROR_STOP=1`).
pub fn needs_legacy_server_sql_filter(client_major: Option<u32>, server_version_num: u32) -> bool {
    client_major.is_some_and(|major| major >= PG_TRANSACTION_TIMEOUT_CLIENT_MAJOR)
        && server_version_num < PG_TRANSACTION_TIMEOUT_MIN_VERSION_NUM
}

/// Stateful line-by-line byte filter for plain SQL emitted by `pg_restore`.
///
/// Tracks `COPY ... FROM stdin;` ... `\.` blocks so user table data is never altered, and
/// strips only top-level zero-indentation `SET transaction_timeout = 0;` preamble statements
/// when targeting servers older than PostgreSQL 17. Preserves `\restrict` / `\unrestrict`
/// meta-commands (CVE-2025-8714 defense) and all DDL/DML statements intact.
#[derive(Debug, Clone)]
pub struct PgSqlCompatFilter {
    server_version_num: u32,
    in_copy_data: bool,
    stripped_lines: u64,
}

impl PgSqlCompatFilter {
    pub fn new(server_version_num: u32) -> Self {
        Self {
            server_version_num,
            in_copy_data: false,
            stripped_lines: 0,
        }
    }

    pub fn stripped_lines(&self) -> u64 {
        self.stripped_lines
    }

    /// Inspect a single raw line (with or without trailing `\r\n` / `\n`).
    /// Returns `true` if the line should be forwarded verbatim, `false` if omitted.
    pub fn should_emit_line(&mut self, raw_line: &[u8]) -> bool {
        let line = strip_eol(raw_line);
        if self.in_copy_data {
            if line == br"\." {
                self.in_copy_data = false;
            }
            return true;
        }
        if is_copy_from_stdin_header(line) {
            self.in_copy_data = true;
            return true;
        }
        if self.server_version_num < PG_TRANSACTION_TIMEOUT_MIN_VERSION_NUM
            && is_pg17_transaction_timeout_preamble(line)
        {
            self.stripped_lines += 1;
            return false;
        }
        true
    }
}

fn strip_eol(mut line: &[u8]) -> &[u8] {
    if let Some(rest) = line.strip_suffix(b"\n") {
        line = rest;
    }
    if let Some(rest) = line.strip_suffix(b"\r") {
        line = rest;
    }
    line
}

fn is_copy_from_stdin_header(line: &[u8]) -> bool {
    let trimmed = trim_ascii(line);
    if trimmed.len() < "COPY x FROM stdin;".len() {
        return false;
    }
    let starts_copy = trimmed
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"COPY "));
    let ends_stdin = trimmed
        .get(trimmed.len() - 12..)
        .is_some_and(|s| s.eq_ignore_ascii_case(b" FROM stdin;"));
    starts_copy && ends_stdin
}

fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// Strictly match the zero-indentation preamble statement emitted by PostgreSQL 17+
/// `pg_dump` / `pg_restore` (`SET transaction_timeout = 0;`). Indented lines (such as
/// inside function bodies) or arbitrary values are never matched.
fn is_pg17_transaction_timeout_preamble(line: &[u8]) -> bool {
    if line.first().is_some_and(u8::is_ascii_whitespace) {
        return false;
    }
    line.eq_ignore_ascii_case(b"SET transaction_timeout = 0;")
}

/// Convenience in-memory helper for unit tests.
pub fn filter_sql_stream_for_server(input: &[u8], server_version_num: u32) -> Vec<u8> {
    let mut filter = PgSqlCompatFilter::new(server_version_num);
    let mut out = Vec::with_capacity(input.len());
    for chunk in input.split_inclusive(|&b| b == b'\n') {
        if filter.should_emit_line(chunk) {
            out.extend_from_slice(chunk);
        }
    }
    out
}

/// Outcome of streaming `pg_restore` stdout through [`PgSqlCompatFilter`] into `psql` stdin.
#[derive(Debug)]
pub struct StreamFilterOutcome {
    pub stripped_lines: u64,
    pub broken_pipe: bool,
}

/// Stream SQL lines from `reader` through `filter` into `writer` with O(1) memory overhead.
///
/// If `writer` returns `ErrorKind::BrokenPipe` (for example, because `psql` exited early on
/// `ON_ERROR_STOP=1`), stops pumping cleanly and sets `broken_pipe = true` so callers always
/// inspect and report `psql`'s actual stderr rather than masking it behind a generic pipe error.
pub async fn stream_filtered_sql<R, W>(
    mut reader: R,
    mut writer: W,
    server_version_num: u32,
) -> Result<StreamFilterOutcome, String>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut filter = PgSqlCompatFilter::new(server_version_num);
    let mut buf = Vec::with_capacity(8192);
    loop {
        buf.clear();
        let n = reader
            .read_until(b'\n', &mut buf)
            .await
            .map_err(|err| format!("failed reading SQL stream from pg_restore: {err}"))?;
        if n == 0 {
            break;
        }
        if filter.should_emit_line(&buf) {
            if let Err(err) = writer.write_all(&buf).await {
                if err.kind() == std::io::ErrorKind::BrokenPipe {
                    return Ok(StreamFilterOutcome {
                        stripped_lines: filter.stripped_lines(),
                        broken_pipe: true,
                    });
                }
                return Err(format!("failed writing SQL stream to psql: {err}"));
            }
        }
    }
    if let Err(err) = writer.flush().await {
        if err.kind() == std::io::ErrorKind::BrokenPipe {
            return Ok(StreamFilterOutcome {
                stripped_lines: filter.stripped_lines(),
                broken_pipe: true,
            });
        }
        return Err(format!("failed flushing SQL stream to psql: {err}"));
    }
    Ok(StreamFilterOutcome {
        stripped_lines: filter.stripped_lines(),
        broken_pipe: false,
    })
}
