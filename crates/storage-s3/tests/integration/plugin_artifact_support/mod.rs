//! Shared loopback HTTP scripted S3 harness for `S3PluginArtifactStore` integration tests.
#![allow(dead_code)]

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use agistack_storage_s3::{plugin_artifact_store::S3PluginArtifactStore, S3Config, S3ObjectStore};
use sha2::{Digest, Sha256};

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub struct RecordedRequest {
    pub method: String,
    pub target: String,
    pub if_none_match: Option<String>,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

pub struct ScriptedResponse {
    pub status: &'static str,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    pub content_length_override: Option<usize>,
    pub delay_ms: u64,
    pub split_body_at: Option<usize>,
    pub body_delay_ms: u64,
}

impl ScriptedResponse {
    pub fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: "200 OK",
            content_type: "application/octet-stream",
            body: body.into(),
            content_length_override: None,
            delay_ms: 0,
            split_body_at: None,
            body_delay_ms: 0,
        }
    }

    pub fn ok_delayed(body: impl Into<Vec<u8>>, delay_ms: u64) -> Self {
        Self {
            delay_ms,
            ..Self::ok(body)
        }
    }

    pub fn ok_stalled_body(
        prefix: impl Into<Vec<u8>>,
        declared_len: usize,
        body_delay_ms: u64,
    ) -> Self {
        let prefix = prefix.into();
        let split = prefix.len();
        Self {
            status: "200 OK",
            content_type: "application/octet-stream",
            body: prefix,
            content_length_override: Some(declared_len),
            delay_ms: 0,
            split_body_at: Some(split),
            body_delay_ms,
        }
    }

    pub fn ok_delayed_headers_and_slow_body(
        full_body: impl Into<Vec<u8>>,
        split_at: usize,
        header_delay_ms: u64,
        body_delay_ms: u64,
    ) -> Self {
        Self {
            status: "200 OK",
            content_type: "application/octet-stream",
            body: full_body.into(),
            content_length_override: None,
            delay_ms: header_delay_ms,
            split_body_at: Some(split_at),
            body_delay_ms,
        }
    }

    pub fn ok_truncated_body(partial: impl Into<Vec<u8>>, declared_len: usize) -> Self {
        Self {
            status: "200 OK",
            content_type: "application/octet-stream",
            body: partial.into(),
            content_length_override: Some(declared_len),
            delay_ms: 0,
            split_body_at: None,
            body_delay_ms: 0,
        }
    }

    pub fn xml(status: &'static str, xml: &'static str) -> Self {
        Self {
            status,
            content_type: "application/xml",
            body: xml.as_bytes().to_vec(),
            content_length_override: None,
            delay_ms: 0,
            split_body_at: None,
            body_delay_ms: 0,
        }
    }
}

pub struct ScriptedS3Server {
    stop: Arc<AtomicBool>,
    handle: thread::JoinHandle<Vec<RecordedRequest>>,
}

impl ScriptedS3Server {
    /// Wait for every scripted response to be consumed and return all recorded requests.
    pub fn join(self) -> Vec<RecordedRequest> {
        self.handle.join().expect("scripted S3 server panicked")
    }

    /// Signal the server to stop waiting for any unused trailing sentinel responses and join.
    pub fn stop_and_join(self) -> Vec<RecordedRequest> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().expect("scripted S3 server panicked")
    }
}

pub fn spawn_scripted_s3(
    responses: Vec<ScriptedResponse>,
) -> (String, Arc<AtomicUsize>, ScriptedS3Server) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback s3");
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);

    let handle = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let mut recorded = Vec::with_capacity(responses.len());
        let mut delayed_responders: Vec<thread::JoinHandle<()>> = Vec::new();
        for resp in responses {
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut stream = loop {
                if stop_bg.load(Ordering::SeqCst) {
                    for responder in delayed_responders {
                        let _ = responder.join();
                    }
                    return recorded;
                }
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!(
                        "scripted S3 accept failed after {} reqs: {e}",
                        recorded.len()
                    ),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());

            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap().to_string();
            let target = parts.next().unwrap().to_string();

            let mut content_length = 0usize;
            let mut if_none_match = None;
            let mut content_type = None;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    let v = value.trim();
                    if name.eq_ignore_ascii_case("Content-Length") {
                        content_length = v.parse().unwrap_or(0);
                    } else if name.eq_ignore_ascii_case("If-None-Match") {
                        if_none_match = Some(v.to_string());
                    } else if name.eq_ignore_ascii_case("Content-Type") {
                        content_type = Some(v.to_string());
                    } else if name.eq_ignore_ascii_case("Expect")
                        && v.eq_ignore_ascii_case("100-continue")
                    {
                        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").unwrap();
                    }
                }
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).unwrap();
            hits_bg.fetch_add(1, Ordering::SeqCst);
            recorded.push(RecordedRequest {
                method,
                target,
                if_none_match,
                content_type,
                body,
            });

            let declared_len = resp.content_length_override.unwrap_or(resp.body.len());
            let async_delay = resp.delay_ms > 0 || resp.body_delay_ms > 0;
            let respond = move |mut s: std::net::TcpStream| {
                if resp.delay_ms > 0 {
                    thread::sleep(Duration::from_millis(resp.delay_ms));
                }
                let _ = write!(
                    s,
                    "HTTP/1.1 {}\r\nContent-Length: {}\r\nContent-Type: {}\r\nConnection: close\r\n\r\n",
                    resp.status, declared_len, resp.content_type
                );
                let _ = s.flush();
                if let Some(split) = resp.split_body_at {
                    let head = &resp.body[..split.min(resp.body.len())];
                    let tail = &resp.body[split.min(resp.body.len())..];
                    if !head.is_empty() {
                        let _ = s.write_all(head);
                        let _ = s.flush();
                    }
                    if resp.body_delay_ms > 0 {
                        thread::sleep(Duration::from_millis(resp.body_delay_ms));
                    }
                    if !tail.is_empty() {
                        let _ = s.write_all(tail);
                    }
                } else if !resp.body.is_empty() {
                    let _ = s.write_all(&resp.body);
                }
            };
            if async_delay {
                delayed_responders.push(thread::spawn(move || respond(stream)));
            } else {
                respond(stream);
            }
        }
        for responder in delayed_responders {
            let _ = responder.join();
        }
        recorded
    });

    (endpoint, hits, ScriptedS3Server { stop, handle })
}

pub fn build_store(
    endpoint: &str,
    prefix: Option<&str>,
    project_id: &str,
    max_retry_attempts: u32,
) -> S3PluginArtifactStore {
    let mut cfg = S3Config::new("plugin-bucket", "us-east-1", "test-ak", "test-sk");
    cfg.endpoint = Some(endpoint.to_string());
    cfg.force_path_style = true;
    cfg.max_retry_attempts = Some(max_retry_attempts);
    cfg.operation_timeout_ms = 10_000;
    cfg.operation_attempt_timeout_ms = Some(5_000);
    let client = cfg.build_sdk_client().expect("build sdk client");
    S3PluginArtifactStore::new(
        S3ObjectStore::new(client, "plugin-bucket"),
        prefix,
        project_id,
    )
    .expect("build plugin artifact store")
    .with_s3_config(&cfg)
    .expect("apply s3 transfer policy")
}
