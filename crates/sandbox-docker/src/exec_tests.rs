use super::*;

#[test]
fn append_bounded_enforces_exact_cap_and_sets_truncated_flag() {
    let mut buf = Vec::new();
    let mut truncated = false;
    append_bounded(&mut buf, &mut truncated, b"hello ", 8);
    assert!(!truncated);
    assert_eq!(buf, b"hello ");
    append_bounded(&mut buf, &mut truncated, b"world!", 8);
    assert!(truncated);
    assert_eq!(buf, b"hello wo");
    append_bounded(&mut buf, &mut truncated, b"more", 8);
    assert!(truncated);
    assert_eq!(buf, b"hello wo");
}

#[test]
fn build_exec_env_strips_spoofed_token_and_injects_unique_marker() {
    let spec_env = vec![
        ("FOO".into(), "bar".into()),
        (EXEC_TOKEN_ENV_KEY.into(), "spoofed-caller-token".into()),
        ("BAZ".into(), "1".into()),
    ];
    let env = build_exec_env(&spec_env, "agistack-exec-real123");
    assert!(env.contains(&"FOO=bar".to_string()));
    assert!(env.contains(&"BAZ=1".to_string()));
    assert!(env.contains(&"AGISTACK_EXEC_TOKEN=agistack-exec-real123".to_string()));
    assert!(!env.iter().any(|e| e.contains("spoofed-caller-token")));
    assert_eq!(
        env.iter()
            .filter(|e| e.starts_with("AGISTACK_EXEC_TOKEN="))
            .count(),
        1
    );
}

#[cfg(target_os = "linux")]
#[test]
fn kill_script_terminates_tagged_process_tree_and_spares_untagged() {
    use std::process::{Command, Stdio};

    let token = format!("agistack-test-kill-{}", uuid::Uuid::new_v4().simple());
    let mut tagged = Command::new("sh")
        .args(["-c", "sleep 30 & sleep 30 & wait"])
        .env(EXEC_TOKEN_ENV_KEY, &token)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn tagged process tree");
    let mut untagged = Command::new("sh")
        .args(["-c", "sleep 30"])
        .env_remove(EXEC_TOKEN_ENV_KEY)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn untagged sibling");

    // Let children settle into /proc.
    std::thread::sleep(Duration::from_millis(120));

    let kill_cmd = build_kill_exec_cmd(&token);
    let kill_status = Command::new(&kill_cmd[0])
        .args(&kill_cmd[1..])
        .env_remove(EXEC_TOKEN_ENV_KEY)
        .status()
        .expect("run kill script");
    assert!(kill_status.success());

    let deadline = Instant::now() + Duration::from_secs(3);
    let tagged_status = loop {
        if let Some(st) = tagged.try_wait().unwrap() {
            break st;
        }
        assert!(Instant::now() < deadline, "tagged process was not killed");
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        !tagged_status.success(),
        "tagged process must be terminated by SIGKILL"
    );

    // Verify untagged sibling is still alive, then clean it up.
    assert!(
        untagged.try_wait().unwrap().is_none(),
        "untagged sibling process must NOT be killed"
    );
    let _ = untagged.kill();
    let _ = untagged.wait();
}

#[cfg(unix)]
mod unix_mock_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixListener;

    #[derive(Default)]
    struct RecordedRequests {
        create_exec_bodies: Vec<String>,
        inspect_exec_called: bool,
    }

    async fn read_http_request(stream: &mut tokio::net::UnixStream) -> (String, String) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut tmp).await.unwrap_or(0);
            if n == 0 {
                return (String::new(), String::new());
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let header_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let content_len = header_str
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while buf.len() < header_end + content_len {
            let n = stream.read(&mut tmp).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let body = String::from_utf8_lossy(&buf[header_end..header_end + content_len]).into_owned();
        let req_line = header_str.lines().next().unwrap_or("").to_string();
        (req_line, body)
    }

    async fn spawn_mock_docker_socket() -> (
        std::path::PathBuf,
        Arc<Mutex<RecordedRequests>>,
        tokio::task::JoinHandle<()>,
    ) {
        let sock_path = std::env::temp_dir().join(format!(
            "agistack-mock-docker-exec-{}.sock",
            uuid::Uuid::new_v4().simple()
        ));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();
        let recorded = Arc::new(Mutex::new(RecordedRequests::default()));
        let rec_clone = Arc::clone(&recorded);
        let handle = tokio::spawn(async move {
            let mut exec_counter = 0usize;
            while let Ok((mut stream, _)) = listener.accept().await {
                let rec = Arc::clone(&rec_clone);
                exec_counter += 1;
                let conn_id = exec_counter;
                tokio::spawn(async move {
                    loop {
                        let (req_line, body) = read_http_request(&mut stream).await;
                        if req_line.is_empty() {
                            break;
                        }
                        if req_line.contains("/_ping") {
                            let _ = stream
                                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK")
                                .await;
                        } else if req_line.starts_with("POST ") && req_line.contains("/exec ") {
                            let exec_idx = {
                                let mut g = rec.lock().unwrap();
                                g.create_exec_bodies.push(body);
                                g.create_exec_bodies.len()
                            };
                            let resp_body = format!(r#"{{"Id":"exec-{conn_id}-{exec_idx}"}}"#);
                            let resp = format!(
                                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                                resp_body.len(),
                                resp_body
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                        } else if req_line.starts_with("POST ") && req_line.contains("/start ") {
                            if body.contains("\"Detach\":true") {
                                let _ = stream
                                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                                    .await;
                            } else {
                                // Stall attached upgraded stream until client times out or cancels.
                                let _ = stream
                                    .write_all(
                                        b"HTTP/1.1 101 UPGRADED\r\nContent-Type: application/vnd.docker.raw-stream\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n",
                                    )
                                    .await;
                                tokio::time::sleep(Duration::from_secs(10)).await;
                                break;
                            }
                        } else if req_line.starts_with("GET ") && req_line.contains("/json ") {
                            rec.lock().unwrap().inspect_exec_called = true;
                            let resp_body = r#"{"Running":true,"Pid":48291,"ExitCode":0}"#;
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                                resp_body.len(),
                                resp_body
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                        } else {
                            let _ = stream
                                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                                .await;
                        }
                    }
                });
            }
        });
        (sock_path, recorded, handle)
    }

    fn extract_exec_token(create_body: &str) -> String {
        let marker = "AGISTACK_EXEC_TOKEN=";
        let idx = create_body
            .find(marker)
            .expect("initial exec Env must contain AGISTACK_EXEC_TOKEN");
        let rest = &create_body[idx + marker.len()..];
        let end = rest.find('"').expect("closing quote after token");
        rest[..end].to_string()
    }

    #[tokio::test]
    async fn mock_docker_unix_socket_timeout_kills_by_exec_token_not_host_pid() {
        let (sock_path, recorded, server) = spawn_mock_docker_socket().await;
        let runtime = DockerContainerRuntime::connect_unix(sock_path.to_str().unwrap())
            .await
            .unwrap();

        let out = runtime
            .exec_in_container(
                "ctr-timeout",
                &DockerExecSpec {
                    cmd: vec!["sleep".into(), "30".into()],
                    env: vec![(EXEC_TOKEN_ENV_KEY.into(), "spoofed".into())],
                    working_dir: Some("/workspace".into()),
                    timeout_ms: 200,
                    max_output_bytes: 4096,
                    cancel: None,
                },
            )
            .await
            .unwrap();

        assert!(out.timed_out);
        assert_eq!(out.exit_code, 124);

        let rec = recorded.lock().unwrap();
        assert!(
            !rec.inspect_exec_called,
            "kill_running_exec must NOT inspect_exec for host PID"
        );
        assert_eq!(rec.create_exec_bodies.len(), 2);
        let token = extract_exec_token(&rec.create_exec_bodies[0]);
        assert!(token.starts_with("agistack-exec-"));
        assert_ne!(token, "spoofed");

        let kill_body = &rec.create_exec_bodies[1];
        assert!(kill_body.contains("/proc/[0-9]*"));
        assert!(kill_body.contains(&token));
        assert!(!kill_body.contains("48291"));
        assert!(
            !kill_body.contains("AGISTACK_EXEC_TOKEN=agistack-exec-"),
            "kill exec Env must NOT carry AGISTACK_EXEC_TOKEN"
        );

        server.abort();
        let _ = std::fs::remove_file(&sock_path);
    }

    #[tokio::test]
    async fn mock_docker_unix_socket_cancel_kills_by_exec_token_not_host_pid() {
        let (sock_path, recorded, server) = spawn_mock_docker_socket().await;
        let runtime = DockerContainerRuntime::connect_unix(sock_path.to_str().unwrap())
            .await
            .unwrap();

        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            cancel_trigger.cancel();
        });

        let out = runtime
            .exec_in_container(
                "ctr-cancel",
                &DockerExecSpec {
                    cmd: vec!["sleep".into(), "30".into()],
                    env: Vec::new(),
                    working_dir: Some("/workspace".into()),
                    timeout_ms: 10_000,
                    max_output_bytes: 4096,
                    cancel: Some(cancel),
                },
            )
            .await
            .unwrap();

        assert!(out.cancelled);
        assert_eq!(out.exit_code, -1);

        let rec = recorded.lock().unwrap();
        assert!(!rec.inspect_exec_called);
        assert_eq!(rec.create_exec_bodies.len(), 2);
        let token = extract_exec_token(&rec.create_exec_bodies[0]);
        let kill_body = &rec.create_exec_bodies[1];
        assert!(kill_body.contains("/proc/[0-9]*"));
        assert!(kill_body.contains(&token));
        assert!(!kill_body.contains("48291"));

        server.abort();
        let _ = std::fs::remove_file(&sock_path);
    }
}
