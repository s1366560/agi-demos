//! Mock-HTTP unit tests for `S3ObjectStore::put_file_bounded` (single PUT + multipart + abort)
//! and `S3ObjectStore::get_to_file_bounded` (streaming + limit enforcement + partial cleanup).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::{connect_with_config, S3Config};

#[derive(Clone, Debug, Default)]
enum GetMode {
    #[default]
    Normal,
    FakeOversizedContentLength(usize),
    ChunkedOverflow(usize),
}

#[derive(Default)]
struct MockMultipartState {
    objects: BTreeMap<String, Vec<u8>>,
    uploads: BTreeMap<String, (String, BTreeMap<usize, Vec<u8>>)>,
    next_upload_seq: usize,
    fail_part_number: Option<usize>,
    aborted_uploads: Vec<String>,
    get_mode: GetMode,
}

struct MiniS3 {
    endpoint: String,
    state: Arc<Mutex<MockMultipartState>>,
    requests: Arc<AtomicUsize>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MiniS3 {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl MiniS3 {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mini s3");
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(MockMultipartState::default()));
        let requests = Arc::new(AtomicUsize::new(0));
        let st_bg = Arc::clone(&state);
        let req_bg = Arc::clone(&requests);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let st = Arc::clone(&st_bg);
                let rq = Arc::clone(&req_bg);
                tokio::spawn(async move {
                    let _ = handle_conn(stream, st, rq).await;
                });
            }
        });
        Self {
            endpoint: format!("http://127.0.0.1:{}", addr.port()),
            state,
            requests,
            handle,
        }
    }

    fn config(&self) -> S3Config {
        let mut cfg = S3Config::new("bk-bucket", "us-east-1", "test-ak", "test-sk");
        cfg.endpoint = Some(self.endpoint.clone());
        cfg.force_path_style = true;
        cfg.ensure_bucket = false;
        cfg
    }
}

async fn read_http_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();

    let mut content_len: usize = 0;
    let mut is_chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k_lc = k.trim().to_ascii_lowercase();
            let v_tr = v.trim();
            if k_lc == "content-length" {
                content_len = v_tr.parse().unwrap_or(0);
            } else if k_lc == "transfer-encoding" && v_tr.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            }
        }
    }

    let mut body = buf[header_end..].to_vec();
    if is_chunked {
        while !body.windows(5).any(|w| w == b"0\r\n\r\n") {
            let n = stream.read(&mut tmp).await.ok()?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body = decode_chunked(&body);
    } else {
        while body.len() < content_len {
            let n = stream.read(&mut tmp).await.ok()?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(content_len);
    }
    Some((method, target, body))
}

fn decode_chunked(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = raw.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&raw[..pos])
            .unwrap_or("0")
            .split(';')
            .next()
            .unwrap_or("0")
            .trim();
        let size = usize::from_str_radix(size_str, 16).unwrap_or(0);
        raw = &raw[pos + 2..];
        if size == 0 || raw.len() < size {
            break;
        }
        out.extend_from_slice(&raw[..size]);
        raw = raw.get(size + 2..).unwrap_or(&[]);
    }
    out
}

fn parse_query(query: &str) -> BTreeMap<String, String> {
    query
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|kv| match kv.split_once('=') {
            Some((k, v)) => (k.to_string(), v.to_string()),
            None => (kv.to_string(), String::new()),
        })
        .collect()
}

async fn write_response(
    stream: &mut TcpStream,
    status: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut resp = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        resp.push_str(&format!("{k}: {v}\r\n"));
    }
    resp.push_str("\r\n");
    stream.write_all(resp.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

async fn handle_conn(
    mut stream: TcpStream,
    state: Arc<Mutex<MockMultipartState>>,
    requests: Arc<AtomicUsize>,
) -> std::io::Result<()> {
    let Some((method, target, body)) = read_http_request(&mut stream).await else {
        return Ok(());
    };
    requests.fetch_add(1, Ordering::SeqCst);
    let (path, query_str) = target.split_once('?').unwrap_or((&target, ""));
    let query = parse_query(query_str);
    let trimmed = path.trim_start_matches('/');
    let (bucket, key) = match trimmed.split_once('/') {
        Some((b, k)) if !k.is_empty() => (b, k),
        _ => {
            if method == "HEAD" {
                return write_response(&mut stream, "200 OK", &[], &[]).await;
            }
            return write_response(&mut stream, "404 Not Found", &[], &[]).await;
        }
    };

    match method.as_str() {
        "POST" if query.contains_key("uploads") => {
            let upload_id = {
                let mut st = state.lock().unwrap();
                st.next_upload_seq += 1;
                let upload_id = format!("up-{}", st.next_upload_seq);
                st.uploads
                    .insert(upload_id.clone(), (key.to_string(), BTreeMap::new()));
                upload_id
            };
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
                 <InitiateMultipartUploadResult>\
                 <Bucket>{bucket}</Bucket><Key>{key}</Key><UploadId>{upload_id}</UploadId>\
                 </InitiateMultipartUploadResult>"
            );
            write_response(
                &mut stream,
                "200 OK",
                &[("Content-Type", "application/xml")],
                xml.as_bytes(),
            )
            .await
        }
        "PUT" if query.contains_key("uploadId") && query.contains_key("partNumber") => {
            let upload_id = query.get("uploadId").cloned().unwrap_or_default();
            let part_num: usize = query
                .get("partNumber")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let outcome = {
                let mut st = state.lock().unwrap();
                if st.fail_part_number == Some(part_num) {
                    Err(("500 Internal Server Error", b"part fail".as_slice()))
                } else if let Some((_, parts)) = st.uploads.get_mut(&upload_id) {
                    parts.insert(part_num, body);
                    Ok(format!("\"part-{part_num}\""))
                } else {
                    Err(("404 Not Found", b"NoSuchUpload".as_slice()))
                }
            };
            match outcome {
                Ok(etag) => write_response(&mut stream, "200 OK", &[("ETag", &etag)], &[]).await,
                Err((status, msg)) => write_response(&mut stream, status, &[], msg).await,
            }
        }
        "POST" if query.contains_key("uploadId") => {
            let upload_id = query.get("uploadId").cloned().unwrap_or_default();
            let completed = {
                let mut st = state.lock().unwrap();
                if let Some((stored_key, parts)) = st.uploads.remove(&upload_id) {
                    let mut combined = Vec::new();
                    for (_, bytes) in parts {
                        combined.extend_from_slice(&bytes);
                    }
                    st.objects.insert(stored_key, combined);
                    true
                } else {
                    false
                }
            };
            if completed {
                let xml = format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
                     <CompleteMultipartUploadResult>\
                     <Bucket>{bucket}</Bucket><Key>{key}</Key><ETag>\"mp-final\"</ETag>\
                     </CompleteMultipartUploadResult>"
                );
                write_response(
                    &mut stream,
                    "200 OK",
                    &[("Content-Type", "application/xml")],
                    xml.as_bytes(),
                )
                .await
            } else {
                write_response(&mut stream, "404 Not Found", &[], b"NoSuchUpload").await
            }
        }
        "DELETE" if query.contains_key("uploadId") => {
            let upload_id = query.get("uploadId").cloned().unwrap_or_default();
            {
                let mut st = state.lock().unwrap();
                st.uploads.remove(&upload_id);
                st.aborted_uploads.push(upload_id);
            }
            write_response(&mut stream, "204 No Content", &[], &[]).await
        }
        "PUT" => {
            state.lock().unwrap().objects.insert(key.to_string(), body);
            write_response(&mut stream, "200 OK", &[("ETag", "\"single\"")], &[]).await
        }
        "GET" => {
            let (mode, data) = {
                let st = state.lock().unwrap();
                (st.get_mode.clone(), st.objects.get(key).cloned())
            };
            match mode {
                GetMode::FakeOversizedContentLength(len) => {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
                    );
                    stream.write_all(hdr.as_bytes()).await?;
                    stream.flush().await
                }
                GetMode::ChunkedOverflow(total_bytes) => {
                    let hdr = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    stream.write_all(hdr.as_bytes()).await?;
                    let chunk = [b'X'; 64];
                    let mut sent = 0usize;
                    while sent < total_bytes {
                        let take = (total_bytes - sent).min(chunk.len());
                        let prefix = format!("{take:x}\r\n");
                        stream.write_all(prefix.as_bytes()).await?;
                        stream.write_all(&chunk[..take]).await?;
                        stream.write_all(b"\r\n").await?;
                        sent += take;
                    }
                    stream.write_all(b"0\r\n\r\n").await?;
                    stream.flush().await
                }
                GetMode::Normal => match data {
                    Some(bytes) => write_response(&mut stream, "200 OK", &[], &bytes).await,
                    None => {
                        let xml = "<Error><Code>NoSuchKey</Code></Error>";
                        write_response(&mut stream, "404 Not Found", &[], xml.as_bytes()).await
                    }
                },
            }
        }
        _ => write_response(&mut stream, "405 Method Not Allowed", &[], &[]).await,
    }
}

#[tokio::test]
async fn multipart_upload_download_abort_and_streaming_bounds_work_over_http() {
    let server = MiniS3::start().await;
    let store = connect_with_config(&server.config())
        .await
        .expect("connect mini s3");
    let tmp =
        std::env::temp_dir().join(format!("agistack-s3-file-transfer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    // 1. Single-PUT file upload (<= part_size) and streaming download roundtrip.
    let small_path = tmp.join("small.dump");
    let small_data = b"SMALL-PGDUMP-PAYLOAD".to_vec();
    std::fs::write(&small_path, &small_data).unwrap();
    let uploaded = store
        .put_file_bounded_with_part_size(
            "b1/small.dump",
            &small_path,
            Some("application/octet-stream"),
            64,
            64,
        )
        .await
        .expect("single-put upload");
    assert_eq!(uploaded, small_data.len() as u64);
    let small_out = tmp.join("small-out.dump");
    assert_eq!(
        store
            .get_to_file_bounded("b1/small.dump", &small_out, 64)
            .await
            .unwrap(),
        Some(small_data.len() as u64)
    );
    assert_eq!(std::fs::read(&small_out).unwrap(), small_data);

    // 2. Multi-part file upload (3 parts of 64 bytes + 20 tail = 212 bytes) and streaming download.
    let mp_path = tmp.join("multi.dump");
    let mp_data: Vec<u8> = (0..212).map(|i| ((i * 17 + 5) % 256) as u8).collect();
    std::fs::write(&mp_path, &mp_data).unwrap();
    let uploaded_mp = store
        .put_file_bounded_with_part_size(
            "b1/multi.dump",
            &mp_path,
            Some("application/octet-stream"),
            256,
            64,
        )
        .await
        .expect("multipart upload");
    assert_eq!(uploaded_mp, 212);
    assert_eq!(
        server
            .state
            .lock()
            .unwrap()
            .objects
            .get("b1/multi.dump")
            .map(Vec::as_slice),
        Some(mp_data.as_slice()),
        "server must receive reassembled multipart bytes"
    );
    let mp_out = tmp.join("multi-out.dump");
    assert_eq!(
        store
            .get_to_file_bounded("b1/multi.dump", &mp_out, 212)
            .await
            .unwrap(),
        Some(212)
    );
    assert_eq!(std::fs::read(&mp_out).unwrap(), mp_data);

    // 3. Pre-flight upload limit rejects oversized local file without sending any HTTP request.
    let before_reqs = server.requests.load(Ordering::SeqCst);
    let err = store
        .put_file_bounded_with_part_size("b1/too-big.dump", &mp_path, None, 211, 64)
        .await
        .expect_err("oversized file must fail before upload");
    assert!(err.to_string().contains("exceeds max_bytes limit"));
    assert_eq!(server.requests.load(Ordering::SeqCst), before_reqs);

    // 4. Mid-stream upload_part failure aborts the multipart upload cleanly.
    server.state.lock().unwrap().fail_part_number = Some(2);
    let err = store
        .put_file_bounded_with_part_size("b1/abort.dump", &mp_path, None, 256, 64)
        .await
        .expect_err("part 2 failure must abort multipart upload");
    assert!(!err.to_string().is_empty());
    {
        let st = server.state.lock().unwrap();
        assert_eq!(
            st.aborted_uploads.len(),
            1,
            "AbortMultipartUpload must be called"
        );
        assert!(
            st.uploads.is_empty(),
            "in-flight upload map must be cleared"
        );
        assert!(!st.objects.contains_key("b1/abort.dump"));
    }
    server.state.lock().unwrap().fail_part_number = None;

    // 5. Download missing key returns Ok(None).
    assert_eq!(
        store
            .get_to_file_bounded("b1/missing.dump", &tmp.join("missing.dump"), 256)
            .await
            .unwrap(),
        None
    );

    // 6. Download rejects oversized Content-Length and chunked stream overflow, cleaning up partial file.
    server.state.lock().unwrap().get_mode = GetMode::FakeOversizedContentLength(1024);
    let cl_dest = tmp.join("cl-overflow.dump");
    assert!(store
        .get_to_file_bounded("b1/multi.dump", &cl_dest, 100)
        .await
        .is_err());
    assert!(
        !cl_dest.exists(),
        "destination file must not exist on Content-Length overflow"
    );

    server.state.lock().unwrap().get_mode = GetMode::ChunkedOverflow(256);
    let chunked_dest = tmp.join("chunked-overflow.dump");
    let err = store
        .get_to_file_bounded("b1/multi.dump", &chunked_dest, 100)
        .await
        .expect_err("chunked overflow must be rejected");
    assert!(err.to_string().contains("exceeded max_bytes limit"));
    assert!(
        !chunked_dest.exists(),
        "partial destination file must be removed on streamed overflow"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}
