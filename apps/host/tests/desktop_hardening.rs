//! Real subprocess hardening tests for M1B (`F1.6a`, `F1.6b`, `F1.6c`):
//! 1. Desktop fail-closed `AGISTACK_IPC_SECRET` enforcement before creating `--data-dir`.
//! 2. Unified `.agistack-data.lock` contention across all 4 profiles (`desktop`, `cloud`,
//!    `headless`, `acp`) and clean release on exit (also proving `/dev/null` stdin does
//!    not falsely trigger the watchdog).
//! 3. Desktop parent-death watchdog exiting cleanly on stdin pipe EOF.
//! 4. Cloud strict default `NetworkPolicyMode::Strict` and `AGISTACK_CORS_ORIGINS` env override.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

const STRONG_SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const TEST_IPC_SECRET: &str = "desktop-test-ipc-secret-0123456789abcdef0123456789abcdef";

const SCRUB_ENVS: &[&str] = &[
    "AGISTACK_IPC_SECRET",
    "AGISTACK_PARENT_PID",
    "AGISTACK_CORS_ORIGINS",
    "AGISTACK_BOOTSTRAP_ADMIN_EMAIL",
    "AGISTACK_BOOTSTRAP_ADMIN_PASSWORD",
    "AGISTACK_BOOTSTRAP_ADMIN_ROLE",
    "AGISTACK_BOOTSTRAP_ADMIN_TENANT",
    "SECRET_KEY",
    "AGISTACK_ALLOW_INSECURE_NO_AUTH",
    "DATABASE_URL",
    "AGISTACK_PG_PROJECT_ID",
    "AGISTACK_STORAGE_BACKEND",
    "AGISTACK_S3_BUCKET",
    "S3_BUCKET",
    "AGISTACK_S3_ENDPOINT",
    "S3_ENDPOINT",
    "AGISTACK_S3_ACCESS_KEY",
    "S3_ACCESS_KEY",
    "AGISTACK_S3_SECRET_KEY",
    "S3_SECRET_KEY",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "NEO4J_URI",
    "NEO4J_USER",
    "NEO4J_PASSWORD",
    "AGISTACK_REQUIRE_DOCKER_ON_BOOT",
];

fn host_cmd(cwd: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agistack-host"));
    cmd.current_dir(cwd);
    for key in SCRUB_ENVS {
        cmd.env_remove(key);
    }
    cmd.env("AGISTACK_MODELS_DEV_OFFLINE", "1");
    cmd
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn as_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("child already taken")
    }

    fn stop_and_wait(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.stop_and_wait();
    }
}

fn wait_for_ready_handshake(child: &mut Child, timeout: Duration) -> Value {
    let stdout = child.stdout.take().expect("child stdout piped");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if let Ok(val) = serde_json::from_str::<Value>(&line) {
                if val.get("ready").and_then(Value::as_bool) == Some(true) {
                    let _ = tx.send(val);
                    return;
                }
            }
        }
    });
    rx.recv_timeout(timeout)
        .expect("timed out waiting for agistack-host readiness handshake")
}

struct RawHttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl RawHttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn send_http(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> RawHttpResponse {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect loopback host");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let payload = body.unwrap_or("");
    let mut req =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !payload.is_empty() {
        req.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    req.push_str("\r\n");
    req.push_str(payload);
    stream.write_all(req.as_bytes()).unwrap();
    stream.flush().unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, body_part) = text
        .split_once("\r\n\r\n")
        .expect("valid HTTP response with headers/body split");
    let mut lines = head.lines();
    let status_line = lines.next().expect("HTTP status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("HTTP status code")
        .parse()
        .expect("numeric HTTP status code");
    let parsed_headers = lines
        .filter_map(|line| {
            let (k, v) = line.split_once(':')?;
            Some((k.trim().to_ascii_lowercase(), v.trim().to_string()))
        })
        .collect();
    RawHttpResponse {
        status,
        headers: parsed_headers,
        body: body_part.to_string(),
    }
}

#[test]
fn desktop_boot_fails_closed_without_or_with_empty_ipc_secret_and_creates_no_data_dir() {
    for (label, secret_opt) in [
        ("unset", None),
        ("empty", Some("")),
        ("whitespace", Some("   \t  ")),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("desktop-data");
        let mut cmd = host_cmd(tmp.path());
        if let Some(secret) = secret_opt {
            cmd.env("AGISTACK_IPC_SECRET", secret);
        }
        let out = cmd
            .args([
                "--profile",
                "desktop",
                "--bind",
                "127.0.0.1:0",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--workspace",
                tmp.path().to_str().unwrap(),
                "--skip-default-plugins",
            ])
            .output()
            .expect("spawn desktop host");

        assert!(
            !out.status.success(),
            "desktop boot ({label}) must fail closed without AGISTACK_IPC_SECRET"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("AGISTACK_IPC_SECRET"),
            "stderr ({label}) must cite AGISTACK_IPC_SECRET, got:\n{stderr}"
        );
        assert!(
            !data_dir.exists(),
            "fail-closed boot ({label}) must not create --data-dir"
        );
    }
}

#[test]
fn unified_data_dir_lock_blocks_concurrent_cloud_headless_and_acp_and_releases_on_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("shared-data");

    // Spawn Desktop host with /dev/null stdin (verifying null stdin does NOT false-exit).
    let mut desktop = ChildGuard::new(
        host_cmd(tmp.path())
            .env("AGISTACK_IPC_SECRET", TEST_IPC_SECRET)
            .args([
                "--profile",
                "desktop",
                "--bind",
                "127.0.0.1:0",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--workspace",
                tmp.path().to_str().unwrap(),
                "--skip-default-plugins",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn desktop host"),
    );

    let handshake = wait_for_ready_handshake(desktop.as_mut(), Duration::from_secs(30));
    assert_eq!(handshake["profile"], "desktop");
    assert!(
        data_dir.join(".agistack-data.lock").is_file(),
        "expected unified .agistack-data.lock to exist"
    );

    // Confirm Desktop host stays alive briefly with /dev/null stdin.
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        desktop.as_mut().try_wait().unwrap().is_none(),
        "desktop host with /dev/null stdin must stay alive"
    );

    // Concurrent Cloud, Headless, and ACP on the same --data-dir MUST all fail with lock contention.
    let cloud_out = host_cmd(tmp.path())
        .env("SECRET_KEY", STRONG_SECRET)
        .args([
            "--profile",
            "cloud",
            "--bind",
            "127.0.0.1:0",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--workspace",
            tmp.path().to_str().unwrap(),
            "--skip-default-plugins",
        ])
        .output()
        .expect("spawn concurrent cloud");
    assert!(!cloud_out.status.success(), "concurrent cloud must fail");
    assert!(
        String::from_utf8_lossy(&cloud_out.stderr).contains(".agistack-data.lock"),
        "cloud stderr: {}",
        String::from_utf8_lossy(&cloud_out.stderr)
    );

    let headless_out = host_cmd(tmp.path())
        .args([
            "--profile",
            "headless",
            "--prompt",
            "ping",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--workspace",
            tmp.path().to_str().unwrap(),
            "--skip-default-plugins",
        ])
        .output()
        .expect("spawn concurrent headless");
    assert!(
        !headless_out.status.success(),
        "concurrent headless must fail"
    );
    assert!(
        String::from_utf8_lossy(&headless_out.stderr).contains(".agistack-data.lock"),
        "headless stderr: {}",
        String::from_utf8_lossy(&headless_out.stderr)
    );

    let acp_out = host_cmd(tmp.path())
        .args([
            "--profile",
            "acp",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--workspace",
            tmp.path().to_str().unwrap(),
            "--skip-default-plugins",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("spawn concurrent acp");
    assert!(!acp_out.status.success(), "concurrent acp must fail");
    assert!(
        String::from_utf8_lossy(&acp_out.stderr).contains(".agistack-data.lock"),
        "acp stderr: {}",
        String::from_utf8_lossy(&acp_out.stderr)
    );

    // Stop first Desktop host and confirm a second Desktop host re-acquires cleanly.
    desktop.stop_and_wait();

    let mut second = ChildGuard::new(
        host_cmd(tmp.path())
            .env("AGISTACK_IPC_SECRET", TEST_IPC_SECRET)
            .args([
                "--profile",
                "desktop",
                "--bind",
                "127.0.0.1:0",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--workspace",
                tmp.path().to_str().unwrap(),
                "--skip-default-plugins",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn second desktop host"),
    );
    let second_handshake = wait_for_ready_handshake(second.as_mut(), Duration::from_secs(30));
    assert_eq!(second_handshake["ready"], true);
}

#[test]
fn desktop_parent_death_watchdog_exits_cleanly_on_stdin_pipe_eof() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("watchdog-data");

    let mut desktop = ChildGuard::new(
        host_cmd(tmp.path())
            .env("AGISTACK_IPC_SECRET", TEST_IPC_SECRET)
            .args([
                "--profile",
                "desktop",
                "--bind",
                "127.0.0.1:0",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--workspace",
                tmp.path().to_str().unwrap(),
                "--skip-default-plugins",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn desktop host with piped stdin"),
    );

    let handshake = wait_for_ready_handshake(desktop.as_mut(), Duration::from_secs(30));
    assert_eq!(handshake["ready"], true);

    // Close stdin write-end WITHOUT sending SIGTERM.
    let stdin = desktop.as_mut().stdin.take();
    drop(stdin);

    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = desktop.as_mut().try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "desktop host did not exit within 5s after stdin pipe EOF"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(
        status.code(),
        Some(0),
        "expected clean exit code 0 on stdin EOF, got {status:?}"
    );
}

#[test]
fn cloud_profile_defaults_to_strict_network_policy_and_honors_cors_origins_env() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("cloud-data");

    let mut cloud = ChildGuard::new(
        host_cmd(tmp.path())
            .env("SECRET_KEY", STRONG_SECRET)
            .env("AGISTACK_BOOTSTRAP_ADMIN_EMAIL", "admin@cloud.test")
            .env("AGISTACK_BOOTSTRAP_ADMIN_PASSWORD", "StrongPass!23")
            .env("AGISTACK_CORS_ORIGINS", "https://console.agistack.example")
            .args([
                "--profile",
                "cloud",
                "--bind",
                "127.0.0.1:0",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--workspace",
                tmp.path().to_str().unwrap(),
                "--skip-default-plugins",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn cloud host"),
    );

    let handshake = wait_for_ready_handshake(cloud.as_mut(), Duration::from_secs(30));
    let port = handshake["port"].as_u64().expect("port number") as u16;

    // 1. Login as bootstrapped admin.
    let login_resp = send_http(
        port,
        "POST",
        "/api/v1/auth/login",
        &[("Content-Type", "application/json")],
        Some(r#"{"email":"admin@cloud.test","password":"StrongPass!23"}"#),
    );
    assert_eq!(login_resp.status, 200, "login body: {}", login_resp.body);
    let login_json: Value = serde_json::from_str(&login_resp.body).unwrap();
    let token = login_json["token"].as_str().expect("jwt token");
    let auth_hdr = format!("Bearer {token}");

    // 2. Assert default Cloud network policy is strict.
    let policy_resp = send_http(
        port,
        "GET",
        "/api/v1/security/network-policy",
        &[("Authorization", auth_hdr.as_str())],
        None,
    );
    assert_eq!(policy_resp.status, 200, "policy body: {}", policy_resp.body);
    let policy_json: Value = serde_json::from_str(&policy_resp.body).unwrap();
    assert_eq!(policy_json["policy"]["mode"], "strict");

    // 3. Assert metadata and loopback URLs are denied under Cloud strict default.
    for blocked_url in [
        "http://169.254.169.254/latest/meta-data/",
        "http://127.0.0.1:9000",
    ] {
        let test_resp = send_http(
            port,
            "POST",
            "/api/v1/security/network-policy/test",
            &[
                ("Authorization", auth_hdr.as_str()),
                ("Content-Type", "application/json"),
            ],
            Some(&serde_json::json!({ "url": blocked_url }).to_string()),
        );
        assert_eq!(test_resp.status, 200, "test body: {}", test_resp.body);
        let test_json: Value = serde_json::from_str(&test_resp.body).unwrap();
        assert_eq!(
            test_json["allowed"], false,
            "expected strict Cloud default to deny {blocked_url}"
        );
    }

    // 4. Assert AGISTACK_CORS_ORIGINS overrides profile default (allows configured, omits localhost:3000).
    let allowed_cors = send_http(
        port,
        "OPTIONS",
        "/health",
        &[
            ("Origin", "https://console.agistack.example"),
            ("Access-Control-Request-Method", "GET"),
        ],
        None,
    );
    assert_eq!(
        allowed_cors.header("access-control-allow-origin"),
        Some("https://console.agistack.example")
    );

    let denied_cors = send_http(
        port,
        "OPTIONS",
        "/health",
        &[
            ("Origin", "http://localhost:3000"),
            ("Access-Control-Request-Method", "GET"),
        ],
        None,
    );
    assert_eq!(
        denied_cors.header("access-control-allow-origin"),
        None,
        "AGISTACK_CORS_ORIGINS must override, not append to, http://localhost:3000"
    );
}

#[cfg(unix)]
#[test]
fn desktop_sigterm_under_null_stdin_drains_open_sse_and_releases_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("sigterm-sse-data");

    let mut desktop = ChildGuard::new(
        host_cmd(tmp.path())
            .env("AGISTACK_IPC_SECRET", TEST_IPC_SECRET)
            .args([
                "--profile",
                "desktop",
                "--bind",
                "127.0.0.1:0",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--workspace",
                tmp.path().to_str().unwrap(),
                "--skip-default-plugins",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn desktop host with /dev/null stdin"),
    );

    let handshake = wait_for_ready_handshake(desktop.as_mut(), Duration::from_secs(30));
    let port = handshake["port"].as_u64().expect("port number") as u16;

    // Open a persistent SSE stream and keep the TCP socket open throughout SIGTERM.
    let mut sse = TcpStream::connect(("127.0.0.1", port)).expect("connect SSE socket");
    sse.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let req = format!(
        "GET /api/v1/events/stream?topics=host.* HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-AgiStack-IPC-Secret: {TEST_IPC_SECRET}\r\nAccept: text/event-stream\r\n\r\n"
    );
    sse.write_all(req.as_bytes()).unwrap();
    sse.flush().unwrap();

    let mut reader = BufReader::new(sse.try_clone().unwrap());
    let mut status_line = String::new();
    reader.read_line(&mut status_line).unwrap();
    assert!(
        status_line.contains("200"),
        "expected HTTP 200 on SSE stream, got: {status_line}"
    );
    loop {
        let mut hdr = String::new();
        reader.read_line(&mut hdr).unwrap();
        if hdr == "\r\n" || hdr.is_empty() {
            break;
        }
    }

    // Send SIGTERM (same signal Linux PR_SET_PDEATHSIG delivers) while SSE stays open.
    let pid = desktop.as_mut().id() as libc::pid_t;
    let started = Instant::now();
    // SAFETY: Valid child PID owned by this test process.
    let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
    assert_eq!(rc, 0, "kill(SIGTERM) failed");

    let deadline = Instant::now() + Duration::from_secs(6);
    let status = loop {
        if let Some(st) = desktop.as_mut().try_wait().unwrap() {
            break st;
        }
        assert!(
            Instant::now() < deadline,
            "desktop host hung past 6s on SIGTERM with open SSE and /dev/null stdin"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(
        status.code(),
        Some(0),
        "expected clean exit code 0 within 3s drain cap, got {status:?} after {:?}",
        started.elapsed()
    );
    drop(reader);
    drop(sse);

    // Verify .agistack-data.lock was released by booting a second desktop host on the same data_dir.
    let mut second = ChildGuard::new(
        host_cmd(tmp.path())
            .env("AGISTACK_IPC_SECRET", TEST_IPC_SECRET)
            .args([
                "--profile",
                "desktop",
                "--bind",
                "127.0.0.1:0",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--workspace",
                tmp.path().to_str().unwrap(),
                "--skip-default-plugins",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn second desktop host after SIGTERM"),
    );
    let second_handshake = wait_for_ready_handshake(second.as_mut(), Duration::from_secs(30));
    assert_eq!(second_handshake["ready"], true);
}
