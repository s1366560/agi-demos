//! Unit and subprocess regression tests for `pg_tools` and `pg_compat`.

use std::fs;
use std::path::PathBuf;

use super::*;
use crate::backup_exec::pg_compat::{
    filter_sql_stream_for_server, needs_legacy_server_sql_filter, parse_pg_tool_major_version,
    parse_server_version_num,
};

#[test]
fn filter_pg_restore_toc_strips_extension_and_extension_comments_only() {
    let raw_toc = "\
;
; Archive created at 2026-12-22 05:00:00 UTC
;     dbname: agistack
;     Format: CUSTOM
;
; Selected TOC Entries:
;
2; 3079 16385 EXTENSION - pgcrypto
3; 3079 16422 EXTENSION - vector
4; 0 0 COMMENT - EXTENSION pgcrypto
5; 0 0 COMMENT - EXTENSION vector
6; 0 0 COMMENT - EXTENSION \"uuid-ossp\"
7; 0 0 COMMENT public EXTENSION pg_trgm
215; 1259 16500 TABLE public sessions agistack
216; 1259 16501 TABLE public extension_configs agistack
217; 1259 16510 SEQUENCE public audit_log_id_seq agistack
218; 1255 16520 FUNCTION public touch_updated_at() agistack
219; 0 0 COMMENT - TABLE public sessions agistack
220; 0 0 COMMENT - TABLE public extension agistack
221; 0 0 COMMENT - COLUMN public extension_configs.name agistack
3400; 0 16500 TABLE DATA public sessions agistack
3401; 0 16501 TABLE DATA public extension_configs agistack
3402; 2606 16550 CONSTRAINT public sessions sessions_pkey agistack
3403; 1259 16555 INDEX public idx_sessions_tenant agistack
3404; 2620 16560 TRIGGER public sessions trg_touch_updated_at agistack
";

    let filtered = filter_pg_restore_toc(raw_toc);
    let expected = "\
;
; Archive created at 2026-12-22 05:00:00 UTC
;     dbname: agistack
;     Format: CUSTOM
;
; Selected TOC Entries:
;
215; 1259 16500 TABLE public sessions agistack
216; 1259 16501 TABLE public extension_configs agistack
217; 1259 16510 SEQUENCE public audit_log_id_seq agistack
218; 1255 16520 FUNCTION public touch_updated_at() agistack
219; 0 0 COMMENT - TABLE public sessions agistack
220; 0 0 COMMENT - TABLE public extension agistack
221; 0 0 COMMENT - COLUMN public extension_configs.name agistack
3400; 0 16500 TABLE DATA public sessions agistack
3401; 0 16501 TABLE DATA public extension_configs agistack
3402; 2606 16550 CONSTRAINT public sessions sessions_pkey agistack
3403; 1259 16555 INDEX public idx_sessions_tenant agistack
3404; 2620 16560 TRIGGER public sessions trg_touch_updated_at agistack
";
    assert_eq!(filtered, expected);
}

#[test]
fn parse_database_url_handles_schemes_encoding_ipv6_ssl_and_redacts_debug() {
    let cfg = PgConnectionConfig::parse_database_url(
        "postgresql://agi%40user:p%3Aa%5Cs%40w@db.prod.svc:5433/agistack_db?sslmode=verify-full&sslrootcert=/etc/ssl/ca.crt&connect_timeout=15",
    )
    .expect("parse postgresql url");
    assert_eq!(cfg.host, "db.prod.svc");
    assert_eq!(cfg.port, 5433);
    assert_eq!(cfg.user, "agi@user");
    assert_eq!(cfg.password.as_deref(), Some("p:a\\s@w"));
    assert_eq!(cfg.database, "agistack_db");
    assert_eq!(cfg.sslmode.as_deref(), Some("verify-full"));
    assert_eq!(cfg.sslrootcert.as_deref(), Some("/etc/ssl/ca.crt"));
    assert_eq!(cfg.connect_timeout.as_deref(), Some("15"));

    let dbg = format!("{cfg:?}");
    assert!(dbg.contains("[REDACTED]") && !dbg.contains("p:a\\s@w"));
    assert_eq!(
        cfg.format_pgpass_line().as_deref(),
        Some(r"db.prod.svc:5433:agistack_db:agi@user:p\:a\\s@w")
    );

    let v6 = PgConnectionConfig::parse_database_url(
        "postgres://postgres:sec@[::1]:5432/appdb?sslmode=require",
    )
    .expect("parse ipv6 url");
    assert_eq!(v6.host, "::1");
    assert_eq!(
        v6.format_pgpass_line().as_deref(),
        Some(r"\:\:1:5432:appdb:postgres:sec")
    );

    assert!(PgConnectionConfig::parse_database_url("mysql://u:p@h/db").is_err());
    assert!(PgConnectionConfig::parse_database_url("postgres://u:p@h/").is_err());
    let bad_err =
        PgConnectionConfig::parse_database_url("http://u:super_secret_pw@h/db").unwrap_err();
    assert!(!bad_err.contains("super_secret_pw"));
}

#[test]
fn version_parsers_and_sql_compat_filter_handle_pg17_to_pg16_safely() {
    assert_eq!(
        parse_pg_tool_major_version("pg_restore (PostgreSQL) 17.12 (Debian 17.12-0+deb13u1)\n"),
        Some(17)
    );
    assert_eq!(
        parse_pg_tool_major_version("pg_restore (PostgreSQL) 16.16"),
        Some(16)
    );
    assert_eq!(
        parse_pg_tool_major_version("pg_restore (PostgreSQL) 18beta1"),
        Some(18)
    );
    assert_eq!(parse_pg_tool_major_version("custom wrapper"), None);

    assert_eq!(parse_server_version_num("160016\n").unwrap(), 160_016);
    assert_eq!(parse_server_version_num("170012").unwrap(), 170_012);
    assert!(parse_server_version_num("invalid").is_err());
    assert!(parse_server_version_num("12").is_err());

    assert!(needs_legacy_server_sql_filter(Some(17), 160_016));
    assert!(needs_legacy_server_sql_filter(Some(18), 150_020));
    assert!(!needs_legacy_server_sql_filter(Some(17), 170_012));
    assert!(!needs_legacy_server_sql_filter(Some(16), 160_016));
    assert!(!needs_legacy_server_sql_filter(None, 160_016));

    // Must strip ONLY the single generated preamble `SET transaction_timeout = 0;` line
    // while preserving \restrict/\unrestrict, multiline schema metadata (COMMENT, DEFAULT, VIEW),
    // unindented lines inside dollar-quoted function bodies, COPY rows, and any post-preamble SQL.
    let sql = concat!(
        "--\n",
        "-- PostgreSQL database dump\n",
        "--\n",
        "\n",
        "\\restrict abcd1234\n",
        "\n",
        "-- Dumped from database version 16.16\n",
        "-- Dumped by pg_dump version 17.12 (Debian 17.12-0+deb13u1)\n",
        "\n",
        "SET statement_timeout = 0;\n",
        "SET lock_timeout = 0;\n",
        "SET idle_in_transaction_session_timeout = 0;\n",
        "SET transaction_timeout = 0;\n",
        "SET client_encoding = 'UTF8';\n",
        "SET standard_conforming_strings = on;\n",
        "SELECT pg_catalog.set_config('search_path', '', false);\n",
        "SET check_function_bodies = false;\n",
        "SET xmloption = content;\n",
        "SET client_min_messages = warning;\n",
        "SET row_security = off;\n",
        "\n",
        "CREATE TABLE public.messages (\n",
        "    id integer NOT NULL,\n",
        "    body text DEFAULT 'header\n",
        "SET transaction_timeout = 0;\n",
        "footer'::text\n",
        ");\n",
        "COMMENT ON TABLE public.messages IS 'Table doc\n",
        "SET transaction_timeout = 0;\n",
        "End table doc';\n",
        "COMMENT ON COLUMN public.messages.body IS E'Col doc\\n\n",
        "SET transaction_timeout = 0;\n",
        "End col doc';\n",
        "CREATE VIEW public.v_doc AS SELECT 'view\n",
        "SET transaction_timeout = 0;\n",
        "literal'::text AS note;\n",
        "CREATE FUNCTION public.demo_sql() RETURNS text LANGUAGE sql AS $$\n",
        "SELECT 'fn\n",
        "SET transaction_timeout = 0;\n",
        "end'::text;\n",
        "$$;\n",
        "CREATE FUNCTION public.demo_plpgsql() RETURNS text LANGUAGE plpgsql AS $body$\n",
        "BEGIN\n",
        "/*\n",
        "SET transaction_timeout = 0;\n",
        "*/\n",
        "RETURN 'ok\n",
        "SET transaction_timeout = 0;\n",
        "done';\n",
        "END;\n",
        "$body$;\n",
        "COMMENT ON FUNCTION public.demo_sql() IS 'Fn comment\n",
        "SET transaction_timeout = 0;\n",
        "End fn comment';\n",
        "COPY public.messages (id, body) FROM stdin;\n",
        "1\tSET transaction_timeout = 0;\n",
        "SET transaction_timeout = 0;\n",
        "\\.\n",
        "SET transaction_timeout = 0;\r\n",
        "\\unrestrict abcd1234\n",
    );

    let filtered_pg16 =
        String::from_utf8(filter_sql_stream_for_server(sql.as_bytes(), 160_016)).unwrap();
    let expected_pg16 = sql.replacen("SET transaction_timeout = 0;\n", "", 1);
    assert_eq!(filtered_pg16, expected_pg16);
    assert_eq!(
        filtered_pg16.matches("SET transaction_timeout = 0;").count(),
        11,
        "all 11 post-preamble occurrences across metadata, functions, COPY, and SQL must remain intact"
    );

    // PG 17+ target preserves everything byte-for-byte (including the preamble statement).
    let filtered_pg17 = filter_sql_stream_for_server(sql.as_bytes(), 170_012);
    assert_eq!(filtered_pg17, sql.as_bytes());
}

#[tokio::test]
async fn sql_compat_filter_ends_preamble_before_first_ddl_and_streams_crlf_without_loss() {
    use crate::backup_exec::pg_compat::{stream_filtered_sql, PgSqlCompatFilter};
    use tokio::io::BufReader;

    // 1. Even when the preamble omits `SET transaction_timeout = 0;`, encountering the first
    // DDL/metadata statement (e.g. COMMENT ON TABLE) must lock the filter into pass-through
    // so unindented lines inside multiline SQL literals are NEVER stripped.
    let no_preamble_timeout = concat!(
        "--\n",
        "-- PostgreSQL database dump\n",
        "--\n",
        "\n",
        "SET statement_timeout = 0;\n",
        "SET lock_timeout = 0;\n",
        "COMMENT ON TABLE public.notes IS 'Line 1\n",
        "SET transaction_timeout = 0;\n",
        "Line 3';\n",
        "CREATE FUNCTION public.raw_body() RETURNS text LANGUAGE sql AS $$\n",
        "SET transaction_timeout = 0;\n",
        "$$;\n",
    );
    let mut filter = PgSqlCompatFilter::new(160_016);
    let mut out = Vec::new();
    for line in no_preamble_timeout
        .as_bytes()
        .split_inclusive(|&b| b == b'\n')
    {
        if filter.should_emit_line(line) {
            out.extend_from_slice(line);
        }
    }
    assert_eq!(filter.stripped_lines(), 0);
    assert_eq!(out, no_preamble_timeout.as_bytes());

    // 2. Preamble ending at `SET row_security = off;` or `-- Name:` must prevent stripping
    // any subsequent top-level `SET transaction_timeout = 0;`.
    let after_row_security = concat!(
        "SET statement_timeout = 0;\n",
        "SET row_security = off;\n",
        "SET transaction_timeout = 0;\n",
    );
    assert_eq!(
        filter_sql_stream_for_server(after_row_security.as_bytes(), 160_016),
        after_row_security.as_bytes()
    );

    let after_toc_banner = concat!(
        "-- PostgreSQL database dump\n",
        "-- Name: notes; Type: TABLE; Schema: public; Owner: -\n",
        "SET transaction_timeout = 0;\n",
    );
    assert_eq!(
        filter_sql_stream_for_server(after_toc_banner.as_bytes(), 160_016),
        after_toc_banner.as_bytes()
    );

    // 3. Streaming with CRLF preamble and tiny BufReader capacity must transition cleanly
    // from preamble line scanning to raw pass-through without losing or duplicating bytes.
    let large_payload_row = "x".repeat(90_000);
    let stream_input = format!(
        "-- PostgreSQL database dump\r\n\
         \\restrict key_crlf\r\n\
         SET statement_timeout = 0;\r\n\
         SET lock_timeout = 0;\r\n\
         SET idle_in_transaction_session_timeout = 0;\r\n\
         SET transaction_timeout = 0;\r\n\
         SET client_encoding = 'UTF8';\r\n\
         COMMENT ON TABLE public.big IS 'alpha\n\
         SET transaction_timeout = 0;\n\
         omega';\n\
         COPY public.big (id, payload) FROM stdin;\n\
         1\t{large_payload_row}\n\
         \\.\n\
         \\unrestrict key_crlf\n"
    );
    let expected_stream = stream_input.replacen("SET transaction_timeout = 0;\r\n", "", 1);
    let reader = BufReader::with_capacity(16, stream_input.as_bytes());
    let mut writer = Vec::new();
    let outcome = stream_filtered_sql(reader, &mut writer, 160_016)
        .await
        .expect("stream_filtered_sql succeeds");
    assert_eq!(outcome.stripped_lines, 1);
    assert!(!outcome.broken_pipe);
    assert_eq!(writer, expected_stream.as_bytes());

    // 4. Non-UTF-8 raw bytes (e.g. SQL_ASCII / LATIN1 payloads) pass through intact after preamble.
    let mut raw_bytes = b"SET statement_timeout = 0;\nSET transaction_timeout = 0;\nSET client_encoding = 'LATIN1';\nCOPY t FROM stdin;\n".to_vec();
    raw_bytes.extend_from_slice(&[0xFF, 0xFE, b'\t', 0x80, b'\n']);
    raw_bytes.extend_from_slice(b"\\.\n");
    let mut raw_out = Vec::new();
    let raw_outcome = stream_filtered_sql(
        BufReader::with_capacity(8, raw_bytes.as_slice()),
        &mut raw_out,
        160_016,
    )
    .await
    .expect("non-UTF-8 SQL stream succeeds");
    assert_eq!(raw_outcome.stripped_lines, 1);
    assert!(!raw_outcome.broken_pipe);
    let expected_raw_prefix =
        b"SET statement_timeout = 0;\nSET client_encoding = 'LATIN1';\nCOPY t FROM stdin;\n";
    let mut expected_raw = expected_raw_prefix.to_vec();
    expected_raw.extend_from_slice(&[0xFF, 0xFE, b'\t', 0x80, b'\n']);
    expected_raw.extend_from_slice(b"\\.\n");
    assert_eq!(raw_out, expected_raw);

    // 5. BrokenPipe from writer returns Ok(broken_pipe = true) rather than masking psql stderr.
    let (mut duplex_writer, duplex_reader) = tokio::io::duplex(64);
    drop(duplex_reader);
    let bp_outcome = stream_filtered_sql(
        BufReader::with_capacity(16, stream_input.as_bytes()),
        &mut duplex_writer,
        160_016,
    )
    .await
    .expect("BrokenPipe should report broken_pipe=true without error");
    assert!(bp_outcome.broken_pipe);
}

#[cfg(unix)]
#[tokio::test]
async fn system_pg_tools_passes_creds_via_env_and_0600_pgpass_never_argv() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().expect("tempdir");
    let capture_dump = tmp.path().join("dump-capture.txt");
    let capture_restore = tmp.path().join("restore-capture.txt");
    let fake_dump = tmp.path().join("fake-pg-dump.sh");
    let fake_restore = tmp.path().join("fake-pg-restore.sh");

    let dump_script = format!(
        "#!/bin/sh\nset -eu\n\
         mode=$(stat -c '%a' \"$PGPASSFILE\" 2>/dev/null || stat -f '%Lp' \"$PGPASSFILE\")\n\
         pass_content=$(cat \"$PGPASSFILE\")\n\
         printf 'ARGS=%s\\nHOST=%s\\nPORT=%s\\nUSER=%s\\nDB=%s\\nSSL=%s\\nDBURL=%s\\nPGPW=%s\\nMODE=%s\\nPGPASS=%s\\n' \
           \"$*\" \"$PGHOST\" \"$PGPORT\" \"$PGUSER\" \"$PGDATABASE\" \"${{PGSSLMODE:-}}\" \"${{DATABASE_URL:-}}\" \"${{PGPASSWORD:-}}\" \"$mode\" \"$pass_content\" > \"{}\"\n\
         for a in \"$@\"; do case \"$a\" in --file=*) printf 'PGDMP-FAKE-DATA' > \"${{a#--file=}}\" ;; esac; done\n",
        capture_dump.display()
    );
    fs::write(&fake_dump, dump_script).expect("write fake pg_dump");
    fs::set_permissions(&fake_dump, fs::Permissions::from_mode(0o700)).expect("chmod");

    let restore_script = format!(
        "#!/bin/sh\nset -eu\n\
         if [ \"$1\" = \"--version\" ]; then\n\
           printf 'pg_restore (PostgreSQL) 16.16\\n'\n\
           exit 0\n\
         fi\n\
         if [ \"$1\" = \"--list\" ]; then\n\
           printf '; header\\n2; 3079 16385 EXTENSION - vector\\n3; 0 0 COMMENT - EXTENSION vector\\n10; 1259 16500 TABLE public sessions agistack\\n'\n\
           exit 0\n\
         fi\n\
         mode=$(stat -c '%a' \"$PGPASSFILE\" 2>/dev/null || stat -f '%Lp' \"$PGPASSFILE\")\n\
         toc=''\n\
         for a in \"$@\"; do case \"$a\" in --use-list=*) toc=\"${{a#--use-list=}}\" ;; esac; done\n\
         printf 'ARGS=%s\\nMODE=%s\\nDBURL=%s\\nTOC=%s\\n' \"$*\" \"$mode\" \"${{DATABASE_URL:-}}\" \"$(cat \"$toc\")\" > \"{}\"\n",
        capture_restore.display()
    );
    fs::write(&fake_restore, restore_script).expect("write fake pg_restore");
    fs::set_permissions(&fake_restore, fs::Permissions::from_mode(0o700)).expect("chmod");

    let tools = SystemPgTools {
        pg_dump_bin: fake_dump,
        pg_restore_bin: fake_restore,
        psql_bin: PathBuf::from("psql"),
    };
    let conn = PgConnectionConfig::parse_database_url(
        "postgres://agistack:s3cr3t%3Apass@pg.internal:5432/agistack?sslmode=require",
    )
    .expect("parse conn");
    let dump_path = tmp.path().join("postgres.dump");
    let scratch = tmp.path().join("scratch");
    fs::create_dir_all(&scratch).expect("mkdir scratch");

    tools
        .dump(&conn, &dump_path, &scratch)
        .await
        .expect("fake pg_dump");
    let dump_log = fs::read_to_string(&capture_dump).expect("read dump capture");
    for expected in [
        "HOST=pg.internal",
        "PORT=5432",
        "USER=agistack",
        "DB=agistack",
        "SSL=require",
        "DBURL=\n",
        "PGPW=\n",
        "MODE=600",
        r"PGPASS=pg.internal:5432:agistack:agistack:s3cr3t\:pass",
    ] {
        assert!(
            dump_log.contains(expected),
            "missing '{expected}' in dump log:\n{dump_log}"
        );
    }
    let dump_args = dump_log.lines().next().unwrap_or("");
    assert!(!dump_args.contains("s3cr3t") && !dump_args.contains("postgres://"));
    assert!(fs::read_dir(&scratch)
        .expect("read scratch")
        .filter_map(Result::ok)
        .all(|e| !e.file_name().to_string_lossy().contains("pgpass")));

    tools
        .restore(&conn, &dump_path, &scratch)
        .await
        .expect("fake pg_restore");
    let restore_log = fs::read_to_string(&capture_restore).expect("read restore capture");
    for expected in [
        "MODE=600",
        "DBURL=\n",
        "--clean",
        "--if-exists",
        "--no-owner",
        "--no-privileges",
        "--exit-on-error",
        "--dbname=agistack",
        "TABLE public sessions",
    ] {
        assert!(
            restore_log.contains(expected),
            "missing '{expected}' in restore log:\n{restore_log}"
        );
    }
    assert!(!restore_log.contains("EXTENSION - vector"));
    assert!(!restore_log.contains("COMMENT - EXTENSION"));
    let restore_args = restore_log.lines().next().unwrap_or("");
    assert!(!restore_args.contains("s3cr3t") && !restore_args.contains("postgres://"));
}

#[cfg(unix)]
#[tokio::test]
async fn pg17_client_restores_to_pg16_via_filtered_psql_and_fails_closed_on_errors() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().expect("tempdir");
    let capture_psql_sql = tmp.path().join("psql-stdin.sql");
    let capture_psql_meta = tmp.path().join("psql-meta.txt");
    let capture_direct = tmp.path().join("direct-restore.txt");
    let fake_restore = tmp.path().join("fake-pg17-restore.sh");
    let fake_psql = tmp.path().join("fake-psql.sh");
    let server_ver_file = tmp.path().join("server_ver.txt");
    let fail_mode_file = tmp.path().join("fail_mode.txt");

    fs::write(&server_ver_file, "160016\n").unwrap();
    fs::write(&fail_mode_file, "ok").unwrap();

    let restore_script = format!(
        "#!/bin/sh\nset -eu\n\
         if [ \"$1\" = \"--version\" ]; then\n\
           if [ -n \"${{DATABASE_URL:-}}${{PGPASSWORD:-}}${{PGPASSFILE:-}}\" ]; then\n\
             printf 'sensitive env leaked to pg_restore --version\\n' >&2\n\
             exit 9\n\
           fi\n\
           printf 'pg_restore (PostgreSQL) 17.12 (Debian 17.12-0+deb13u1)\\n'\n\
           exit 0\n\
         fi\n\
         if [ \"$1\" = \"--list\" ]; then\n\
           printf '; header\\n2; 3079 16385 EXTENSION - pgcrypto\\n10; 1259 16500 TABLE public api_keys agistack\\n'\n\
           exit 0\n\
         fi\n\
         has_file_stdout=0\n\
         for a in \"$@\"; do\n\
           case \"$a\" in\n\
             --dbname=*) printf '%s\\n' \"$*\" > \"{}\"; exit 0 ;;\n\
             --file=-) has_file_stdout=1 ;;\n\
           esac\n\
         done\n\
         if [ \"$has_file_stdout\" -ne 1 ]; then\n\
           printf 'pg_restore: error: one of -d/--dbname and -f/--file must be specified\\n' >&2\n\
           exit 1\n\
         fi\n\
         if [ -n \"${{DATABASE_URL:-}}${{PGPASSWORD:-}}${{PGPASSFILE:-}}\" ]; then\n\
           printf 'sensitive env leaked to pg_restore --file=-\\n' >&2\n\
           exit 9\n\
         fi\n\
         mode=$(cat \"{}\")\n\
         cat <<'SQL_EOF'\n\
--\n\
-- PostgreSQL database dump\n\
--\n\
\n\
\\restrict key99\n\
SET statement_timeout = 0;\n\
SET lock_timeout = 0;\n\
SET idle_in_transaction_session_timeout = 0;\n\
SET transaction_timeout = 0;\n\
SET client_encoding = 'UTF8';\n\
COMMENT ON TABLE public.notes IS 'doc\n\
SET transaction_timeout = 0;\n\
end';\n\
CREATE FUNCTION public.note_fn() RETURNS text LANGUAGE sql AS $$\n\
SELECT 'fn\n\
SET transaction_timeout = 0;\n\
end'::text;\n\
$$;\n\
COPY public.notes (body) FROM stdin;\n\
SET transaction_timeout = 0;\n\
\\.\n\
\\unrestrict key99\n\
SQL_EOF\n\
         if [ \"$mode\" = \"psql_early_fail\" ] || [ \"$mode\" = \"psql_early_ok\" ]; then\n\
           i=0\n\
           while [ \"$i\" -lt 4096 ]; do\n\
             printf '-- padding line %04d 0123456789abcdef0123456789abcdef0123456789abcdef\\n' \"$i\"\n\
             i=$((i + 1))\n\
           done\n\
           exit 0\n\
         fi\n\
         if [ \"$mode\" = \"restore_fail\" ] || [ \"$mode\" = \"dual_fail\" ]; then\n\
           printf 'pg_restore: error: corrupt custom archive block\\n' >&2\n\
           exit 1\n\
         fi\n",
        capture_direct.display(),
        fail_mode_file.display()
    );
    fs::write(&fake_restore, restore_script).unwrap();
    fs::set_permissions(&fake_restore, fs::Permissions::from_mode(0o700)).unwrap();

    let psql_script = format!(
        "#!/bin/sh\nset -eu\n\
         for a in \"$@\"; do\n\
           if [ \"$a\" = \"SHOW server_version_num;\" ]; then\n\
             mode=$(cat \"{}\")\n\
             if [ \"$mode\" = \"ver_fail\" ]; then\n\
               printf 'psql: error: password auth failed for secret_pw_999\\n' >&2\n\
               exit 2\n\
             fi\n\
             cat \"{}\"\n\
             exit 0\n\
           fi\n\
         done\n\
         mode=$(stat -c '%a' \"$PGPASSFILE\" 2>/dev/null || stat -f '%Lp' \"$PGPASSFILE\")\n\
         printf 'ARGS=%s\\nMODE=%s\\nDBURL=%s\\n' \"$*\" \"$mode\" \"${{DATABASE_URL:-}}\" > \"{}\"\n\
         fmode=$(cat \"{}\")\n\
         if [ \"$fmode\" = \"psql_early_fail\" ]; then\n\
           printf 'ERROR: early ON_ERROR_STOP abort (secret_pw_999)\\n' >&2\n\
           exit 3\n\
         fi\n\
         if [ \"$fmode\" = \"psql_early_ok\" ]; then\n\
           exit 0\n\
         fi\n\
         cat > \"{}\"\n\
         if [ \"$fmode\" = \"psql_fail\" ] || [ \"$fmode\" = \"dual_fail\" ]; then\n\
           printf 'ERROR: permission denied for schema public (secret_pw_999)\\n' >&2\n\
           exit 3\n\
         fi\n",
        fail_mode_file.display(),
        server_ver_file.display(),
        capture_psql_meta.display(),
        fail_mode_file.display(),
        capture_psql_sql.display()
    );
    fs::write(&fake_psql, psql_script).unwrap();
    fs::set_permissions(&fake_psql, fs::Permissions::from_mode(0o700)).unwrap();

    let tools = SystemPgTools {
        pg_dump_bin: PathBuf::from("pg_dump"),
        pg_restore_bin: fake_restore,
        psql_bin: fake_psql,
    };
    let conn = PgConnectionConfig::parse_database_url(
        "postgres://agistack:secret_pw_999@pg.internal:5432/agistack",
    )
    .unwrap();
    let dump_path = tmp.path().join("postgres.dump");
    fs::write(&dump_path, b"PGDMP").unwrap();
    let scratch = tmp.path().join("scratch");
    fs::create_dir_all(&scratch).unwrap();
    let assert_no_pgpass_left = || {
        assert!(fs::read_dir(&scratch)
            .expect("read scratch")
            .filter_map(Result::ok)
            .all(|e| !e.file_name().to_string_lossy().contains("pgpass")));
    };

    // 1. PG 17.12 client -> PG 16.16 server uses filtered streaming psql path.
    tools
        .restore(&conn, &dump_path, &scratch)
        .await
        .expect("PG 17 -> PG 16 filtered restore succeeds");
    assert_no_pgpass_left();
    assert!(
        !capture_direct.exists(),
        "must not invoke direct pg_restore --dbname on PG17->PG16"
    );
    let psql_meta = fs::read_to_string(&capture_psql_meta).unwrap();
    assert!(psql_meta.contains("--no-psqlrc"));
    assert!(psql_meta.contains("--set=ON_ERROR_STOP=1"));
    assert!(psql_meta.contains("--dbname=agistack"));
    assert!(psql_meta.contains("MODE=600"));
    assert!(psql_meta.contains("DBURL=\n"));
    let streamed_sql = fs::read_to_string(&capture_psql_sql).unwrap();
    assert!(streamed_sql.contains("\\restrict key99\n"));
    assert!(streamed_sql.contains("\\unrestrict key99\n"));
    assert!(streamed_sql.contains("SET statement_timeout = 0;\n"));
    assert!(streamed_sql
        .contains("SET idle_in_transaction_session_timeout = 0;\nSET client_encoding = 'UTF8';\n"));
    // Preamble line stripped; multiline COMMENT, dollar-quoted function, and COPY row preserved verbatim:
    assert_eq!(
        streamed_sql.matches("SET transaction_timeout = 0;").count(),
        3
    );
    assert!(streamed_sql
        .contains("COMMENT ON TABLE public.notes IS 'doc\nSET transaction_timeout = 0;\nend';\n"));
    assert!(streamed_sql.contains(
        "CREATE FUNCTION public.note_fn() RETURNS text LANGUAGE sql AS $$\nSELECT 'fn\nSET transaction_timeout = 0;\nend'::text;\n$$;\n"
    ));
    assert!(streamed_sql
        .contains("COPY public.notes (body) FROM stdin;\nSET transaction_timeout = 0;\n\\.\n"));

    // 2. Fail closed when psql exits non-zero (and redact password from stderr).
    fs::write(&fail_mode_file, "psql_fail").unwrap();
    let err = tools
        .restore(&conn, &dump_path, &scratch)
        .await
        .expect_err("psql SQL error must fail closed");
    assert_no_pgpass_left();
    assert!(err.contains("psql restore failed") && err.contains("permission denied"));
    assert!(!err.contains("secret_pw_999"));

    // 3. Early ON_ERROR_STOP exit while pg_restore streams >256 KiB must not deadlock and must surface psql stderr.
    fs::write(&fail_mode_file, "psql_early_fail").unwrap();
    let err = tools
        .restore(&conn, &dump_path, &scratch)
        .await
        .expect_err("early psql abort must fail closed");
    assert_no_pgpass_left();
    assert!(err.contains("psql restore failed") && err.contains("early ON_ERROR_STOP abort"));
    assert!(!err.contains("secret_pw_999"));

    // 4. Unexpected early stdin close with exit 0 still fails closed via broken_pipe.
    fs::write(&fail_mode_file, "psql_early_ok").unwrap();
    let err = tools
        .restore(&conn, &dump_path, &scratch)
        .await
        .expect_err("premature psql EOF must fail closed");
    assert_no_pgpass_left();
    assert!(
        err.contains("psql closed stdin prematurely") || err.contains("pg_restore failed"),
        "unexpected error: {err}"
    );

    // 5. Fail closed when pg_restore exits non-zero mid-stream.
    fs::write(&fail_mode_file, "restore_fail").unwrap();
    let err = tools
        .restore(&conn, &dump_path, &scratch)
        .await
        .expect_err("pg_restore error must fail closed");
    assert_no_pgpass_left();
    assert!(err.contains("pg_restore failed") && err.contains("corrupt custom archive"));

    // 6. Dual failure surfaces both psql and pg_restore diagnostics (redacted).
    fs::write(&fail_mode_file, "dual_fail").unwrap();
    let err = tools
        .restore(&conn, &dump_path, &scratch)
        .await
        .expect_err("dual failure must fail closed");
    assert_no_pgpass_left();
    assert!(
        err.contains("psql restore failed")
            && err.contains("permission denied")
            && err.contains("pg_restore also exited")
            && err.contains("corrupt custom archive"),
        "expected both diagnostics in error: {err}"
    );
    assert!(!err.contains("secret_pw_999"));

    // 7. Fail closed when server version probe fails (and redact password).
    fs::write(&fail_mode_file, "ver_fail").unwrap();
    let err = tools
        .restore(&conn, &dump_path, &scratch)
        .await
        .expect_err("server version probe failure must fail closed");
    assert_no_pgpass_left();
    assert!(err.contains("server version check failed"));
    assert!(!err.contains("secret_pw_999"));

    // 8. PG 17.12 client -> PG 17.12 server takes direct pg_restore --dbname --exit-on-error fast path.
    fs::write(&fail_mode_file, "ok").unwrap();
    fs::write(&server_ver_file, "170012\n").unwrap();
    tools
        .restore(&conn, &dump_path, &scratch)
        .await
        .expect("PG 17 -> PG 17 direct restore succeeds");
    assert_no_pgpass_left();
    let direct_args = fs::read_to_string(&capture_direct).expect("direct path invoked for PG17");
    assert!(direct_args.contains("--exit-on-error") && direct_args.contains("--dbname=agistack"));
}
