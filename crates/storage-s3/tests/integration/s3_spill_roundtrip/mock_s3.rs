//! Local HTTP/1.1 mock S3 server with cryptographic AWS SigV4 HMAC-SHA256 verification,
//! supporting both path-style and virtual-hosted-style routing and deterministic fault injection.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agistack_storage_s3::S3Config;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

type HmacSha256 = Hmac<Sha256>;

pub const TEST_ACCESS_KEY: &str = "AKIAAGISTACKTEST0001";
pub const TEST_SECRET_KEY: &str = "agistack-test-secret-key-0123456789abcdef";
pub const TEST_REGION: &str = "us-east-1";

#[derive(Clone, Debug)]
pub enum MockFault {
    None,
    Force403,
    Force500,
    OversizedContentLength(usize),
    OversizedChunkedStream(usize),
    InvalidUtf8Body,
}

pub type BucketMap = BTreeMap<String, BTreeMap<String, Vec<u8>>>;

pub struct MockS3Runtime {
    pub buckets: Arc<Mutex<BucketMap>>,
    pub fault: Mutex<MockFault>,
    pub sigv4_verified: AtomicUsize,
    pub put_count: AtomicUsize,
    pub saw_virtual_host: Mutex<bool>,
}

pub struct MockServer {
    pub addr: SocketAddr,
    pub rt: Arc<MockS3Runtime>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl MockServer {
    pub async fn start(initial_buckets: &[&str]) -> Self {
        Self::start_on(IpAddr::V4(Ipv4Addr::LOCALHOST), initial_buckets).await
    }

    pub async fn start_on(bind_ip: IpAddr, initial_buckets: &[&str]) -> Self {
        let listener = TcpListener::bind(SocketAddr::new(bind_ip, 0))
            .await
            .expect("bind mock s3");
        let addr = listener.local_addr().unwrap();
        let mut buckets = BTreeMap::new();
        for b in initial_buckets {
            buckets.insert((*b).to_string(), BTreeMap::new());
        }
        let rt = Arc::new(MockS3Runtime {
            buckets: Arc::new(Mutex::new(buckets)),
            fault: Mutex::new(MockFault::None),
            sigv4_verified: AtomicUsize::new(0),
            put_count: AtomicUsize::new(0),
            saw_virtual_host: Mutex::new(false),
        });
        let rt_bg = Arc::clone(&rt);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let rt_conn = Arc::clone(&rt_bg);
                tokio::spawn(async move {
                    let _ = handle_connection(stream, rt_conn).await;
                });
            }
        });
        Self { addr, rt, handle }
    }

    pub fn set_fault(&self, fault: MockFault) {
        *self.rt.fault.lock().unwrap() = fault;
    }

    pub fn overwrite_raw_object(&self, bucket: &str, key: &str, bytes: Vec<u8>) {
        self.rt
            .buckets
            .lock()
            .unwrap()
            .entry(bucket.to_string())
            .or_default()
            .insert(key.to_string(), bytes);
    }

    pub fn endpoint_url(&self) -> String {
        match self.addr.ip() {
            IpAddr::V4(ip) => format!("http://{ip}:{}", self.addr.port()),
            IpAddr::V6(ip) => format!("http://[{ip}]:{}", self.addr.port()),
        }
    }

    pub fn config(&self, bucket: &str, force_path_style: bool) -> S3Config {
        let mut cfg = S3Config::new(bucket, TEST_REGION, TEST_ACCESS_KEY, TEST_SECRET_KEY);
        cfg.endpoint = Some(self.endpoint_url());
        cfg.force_path_style = force_path_style;
        cfg.ensure_bucket = false;
        cfg
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("hmac key");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

enum SigV4Error {
    SignatureDoesNotMatch(String),
    ContentSha256Mismatch(String),
}

fn verify_sigv4(
    method: &str,
    raw_target: &str,
    headers: &HashMap<String, String>,
    body: &[u8],
) -> Result<(), SigV4Error> {
    let auth = headers
        .get("authorization")
        .ok_or_else(|| SigV4Error::SignatureDoesNotMatch("missing Authorization header".into()))?;
    let rest = auth.strip_prefix("AWS4-HMAC-SHA256 ").ok_or_else(|| {
        SigV4Error::SignatureDoesNotMatch(format!("unexpected auth scheme: {auth}"))
    })?;

    let mut credential = None;
    let mut signed_headers = None;
    let mut signature = None;
    for part in rest.split(',') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix("Credential=") {
            credential = Some(v);
        } else if let Some(v) = part.strip_prefix("SignedHeaders=") {
            signed_headers = Some(v);
        } else if let Some(v) = part.strip_prefix("Signature=") {
            signature = Some(v);
        }
    }
    let cred =
        credential.ok_or_else(|| SigV4Error::SignatureDoesNotMatch("missing Credential".into()))?;
    let signed_hdrs = signed_headers
        .ok_or_else(|| SigV4Error::SignatureDoesNotMatch("missing SignedHeaders".into()))?;
    let provided_sig =
        signature.ok_or_else(|| SigV4Error::SignatureDoesNotMatch("missing Signature".into()))?;

    let cred_parts: Vec<&str> = cred.split('/').collect();
    if cred_parts.len() != 5 || cred_parts[0] != TEST_ACCESS_KEY || cred_parts[4] != "aws4_request"
    {
        return Err(SigV4Error::SignatureDoesNotMatch(format!(
            "invalid credential scope: {cred}"
        )));
    }
    let (date, region, service) = (cred_parts[1], cred_parts[2], cred_parts[3]);
    let amz_date = headers
        .get("x-amz-date")
        .ok_or_else(|| SigV4Error::SignatureDoesNotMatch("missing x-amz-date".into()))?;

    let (path_raw, query_raw) = raw_target.split_once('?').unwrap_or((raw_target, ""));
    let canonical_uri = if path_raw.is_empty() { "/" } else { path_raw };

    let mut q_pairs: Vec<(String, String)> = if query_raw.is_empty() {
        Vec::new()
    } else {
        query_raw
            .split('&')
            .filter(|s| !s.is_empty())
            .map(|kv| {
                let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
                (k.to_string(), v.to_string())
            })
            .collect()
    };
    q_pairs.sort();
    let canonical_query = q_pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");

    let mut canonical_headers = String::new();
    for name in signed_hdrs.split(';') {
        let val = headers
            .get(name)
            .map(|v| v.split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        canonical_headers.push_str(name);
        canonical_headers.push(':');
        canonical_headers.push_str(&val);
        canonical_headers.push('\n');
    }

    let computed_body_hash = sha256_hex(body);
    let payload_hash = match headers.get("x-amz-content-sha256") {
        Some(hdr) => {
            let is_hex_digest = hdr != "UNSIGNED-PAYLOAD"
                && !hdr.starts_with("STREAMING-")
                && hdr.len() == 64
                && hdr.bytes().all(|b| b.is_ascii_hexdigit());
            if is_hex_digest && !hdr.eq_ignore_ascii_case(&computed_body_hash) {
                return Err(SigV4Error::ContentSha256Mismatch(format!(
                    "body sha256 mismatch: header {hdr}, expected {computed_body_hash}"
                )));
            }
            hdr.clone()
        }
        None => computed_body_hash,
    };

    let canonical_request = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_hdrs}\n{payload_hash}"
    );
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256(format!("AWS4{TEST_SECRET_KEY}").as_bytes(), date.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let expected_sig = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    if provided_sig != expected_sig {
        return Err(SigV4Error::SignatureDoesNotMatch(format!(
            "SigV4 mismatch: got {provided_sig}, expected {expected_sig}"
        )));
    }
    Ok(())
}

fn decode_aws_chunked_if_needed(headers: &HashMap<String, String>, raw: &[u8]) -> Vec<u8> {
    let is_aws_chunked = headers
        .get("x-amz-content-sha256")
        .is_some_and(|v| v.starts_with("STREAMING-"))
        || headers
            .get("content-encoding")
            .is_some_and(|v| v.contains("aws-chunked"));
    if !is_aws_chunked {
        return raw.to_vec();
    }
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let Some(rel_end) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let header_line = String::from_utf8_lossy(&raw[pos..pos + rel_end]);
        let size_hex = header_line.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        pos += rel_end + 2;
        if chunk_len == 0 {
            break;
        }
        let end = (pos + chunk_len).min(raw.len());
        out.extend_from_slice(&raw[pos..end]);
        pos = (end + 2).min(raw.len());
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(val) = u8::from_str_radix(&String::from_utf8_lossy(&bytes[i + 1..i + 3]), 16)
            {
                out.push(val);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query_params(raw_query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in raw_query.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

async fn read_http_request(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
) -> Option<(String, String, HashMap<String, String>, Vec<u8>)> {
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let mut tmp = [0u8; 4096];
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let head_bytes = buf.drain(..header_end + 4).collect::<Vec<u8>>();
    let head_str = String::from_utf8_lossy(&head_bytes[..header_end]);
    let mut lines = head_str.lines();
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));

    let raw_body = if is_chunked {
        let mut decoded = Vec::new();
        loop {
            let line_end = loop {
                if let Some(p) = buf.windows(2).position(|w| w == b"\r\n") {
                    break p;
                }
                let mut tmp = [0u8; 4096];
                let n = stream.read(&mut tmp).await.ok()?;
                if n == 0 {
                    return None;
                }
                buf.extend_from_slice(&tmp[..n]);
            };
            let size_line = String::from_utf8_lossy(&buf[..line_end]).to_string();
            buf.drain(..line_end + 2);
            let size = usize::from_str_radix(size_line.split(';').next()?.trim(), 16).ok()?;
            if size == 0 {
                while buf.len() < 2 {
                    let mut tmp = [0u8; 256];
                    let n = stream.read(&mut tmp).await.ok()?;
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                if buf.len() >= 2 {
                    buf.drain(..2);
                }
                break;
            }
            while buf.len() < size + 2 {
                let mut tmp = [0u8; 4096];
                let n = stream.read(&mut tmp).await.ok()?;
                if n == 0 {
                    return None;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            decoded.extend_from_slice(&buf[..size]);
            buf.drain(..size + 2);
        }
        decoded
    } else {
        let len: usize = headers
            .get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        while buf.len() < len {
            let mut tmp = [0u8; 4096];
            let n = stream.read(&mut tmp).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        buf.drain(..len).collect()
    };

    let body = decode_aws_chunked_if_needed(&headers, &raw_body);
    Some((method, target, headers, body))
}

async fn write_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    extra_headers: &[(&str, String)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n",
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

fn s3_error_xml(code: &str, message: &str) -> Vec<u8> {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>{code}</Code><Message>{message}</Message></Error>"
    )
    .into_bytes()
}

fn extract_bucket_and_key(
    headers: &HashMap<String, String>,
    path: &str,
    rt: &MockS3Runtime,
) -> (String, String) {
    let host_no_port = headers
        .get("host")
        .map(|h| h.split(':').next().unwrap_or(h))
        .unwrap_or("");
    if let Some(bucket) = host_no_port.strip_suffix(".localhost") {
        if !bucket.is_empty() {
            *rt.saw_virtual_host.lock().unwrap() = true;
            let key = percent_decode(path.trim_start_matches('/'));
            return (bucket.to_string(), key);
        }
    }
    let trimmed = path.trim_start_matches('/');
    match trimmed.split_once('/') {
        Some((b, k)) => (percent_decode(b), percent_decode(k)),
        None => (percent_decode(trimmed), String::new()),
    }
}

async fn handle_connection(mut stream: TcpStream, rt: Arc<MockS3Runtime>) -> std::io::Result<()> {
    let mut buf = Vec::new();
    while let Some((method, target, headers, body)) = read_http_request(&mut stream, &mut buf).await
    {
        if let Err(err) = verify_sigv4(&method, &target, &headers, &body) {
            let (code, msg) = match err {
                SigV4Error::SignatureDoesNotMatch(m) => ("SignatureDoesNotMatch", m),
                SigV4Error::ContentSha256Mismatch(m) => ("XAmzContentSHA256Mismatch", m),
            };
            let xml = s3_error_xml(code, &msg);
            write_response(&mut stream, 403, "Forbidden", "application/xml", &[], &xml).await?;
            continue;
        }
        rt.sigv4_verified.fetch_add(1, Ordering::SeqCst);

        let fault = rt.fault.lock().unwrap().clone();
        match fault {
            MockFault::Force403 => {
                let xml = s3_error_xml("AccessDenied", "Access Denied");
                write_response(&mut stream, 403, "Forbidden", "application/xml", &[], &xml).await?;
                continue;
            }
            MockFault::Force500 => {
                let xml = s3_error_xml("InternalError", "Simulated 500");
                write_response(
                    &mut stream,
                    500,
                    "Internal Server Error",
                    "application/xml",
                    &[],
                    &xml,
                )
                .await?;
                continue;
            }
            _ => {}
        }

        let (path_raw, query_raw) = target.split_once('?').unwrap_or((&target, ""));
        let query = parse_query_params(query_raw);
        let (bucket, key) = extract_bucket_and_key(&headers, path_raw, &rt);

        if key.is_empty() {
            match method.as_str() {
                "HEAD" => {
                    let exists = rt.buckets.lock().unwrap().contains_key(&bucket);
                    if exists {
                        write_response(&mut stream, 200, "OK", "application/xml", &[], b"").await?;
                    } else {
                        let xml = s3_error_xml("NoSuchBucket", "Bucket does not exist");
                        write_response(&mut stream, 404, "Not Found", "application/xml", &[], &xml)
                            .await?;
                    }
                }
                "PUT" => {
                    rt.buckets.lock().unwrap().entry(bucket).or_default();
                    write_response(&mut stream, 200, "OK", "application/xml", &[], b"").await?;
                }
                "GET" if query.get("list-type").map(String::as_str) == Some("2") => {
                    let prefix = query.get("prefix").map(String::as_str).unwrap_or("");
                    let keys_opt: Option<Vec<String>> = {
                        let guard = rt.buckets.lock().unwrap();
                        guard.get(&bucket).map(|objs| {
                            objs.keys()
                                .filter(|k| k.starts_with(prefix))
                                .cloned()
                                .collect()
                        })
                    };
                    let Some(keys) = keys_opt else {
                        let xml = s3_error_xml("NoSuchBucket", "Bucket does not exist");
                        write_response(&mut stream, 404, "Not Found", "application/xml", &[], &xml)
                            .await?;
                        continue;
                    };
                    let mut xml = format!(
                        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Name>{bucket}</Name><Prefix>{prefix}</Prefix><KeyCount>{}</KeyCount><IsTruncated>false</IsTruncated>",
                        keys.len()
                    );
                    for k in keys {
                        xml.push_str(&format!("<Contents><Key>{k}</Key></Contents>"));
                    }
                    xml.push_str("</ListBucketResult>");
                    write_response(
                        &mut stream,
                        200,
                        "OK",
                        "application/xml",
                        &[],
                        xml.as_bytes(),
                    )
                    .await?;
                }
                _ => {
                    write_response(
                        &mut stream,
                        405,
                        "Method Not Allowed",
                        "text/plain",
                        &[],
                        b"",
                    )
                    .await?;
                }
            }
            continue;
        }

        match method.as_str() {
            "PUT" => {
                rt.put_count.fetch_add(1, Ordering::SeqCst);
                let if_none_match = headers.get("if-none-match").map(String::as_str);
                let outcome = {
                    let mut guard = rt.buckets.lock().unwrap();
                    match guard.get_mut(&bucket) {
                        None => Err((404, "NoSuchBucket", "Bucket does not exist")),
                        Some(objs) => {
                            if if_none_match == Some("*") && objs.contains_key(&key) {
                                Err((412, "PreconditionFailed", "Object already exists"))
                            } else {
                                let etag = format!("\"{}\"", sha256_hex(&body));
                                objs.insert(key.clone(), body);
                                Ok(etag)
                            }
                        }
                    }
                };
                match outcome {
                    Ok(etag) => {
                        write_response(
                            &mut stream,
                            200,
                            "OK",
                            "text/plain",
                            &[("ETag", etag)],
                            b"",
                        )
                        .await?;
                    }
                    Err((status, code, msg)) => {
                        let xml = s3_error_xml(code, msg);
                        write_response(&mut stream, status, code, "application/xml", &[], &xml)
                            .await?;
                    }
                }
            }
            "GET" => {
                match fault {
                    MockFault::OversizedContentLength(fake_len) => {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {fake_len}\r\nConnection: close\r\n\r\n"
                        );
                        stream.write_all(resp.as_bytes()).await?;
                        stream.flush().await?;
                        return Ok(());
                    }
                    MockFault::OversizedChunkedStream(total_bytes) => {
                        let resp = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                        stream.write_all(resp.as_bytes()).await?;
                        let chunk = vec![b'x'; 2048];
                        let mut sent = 0usize;
                        while sent < total_bytes {
                            let take = (total_bytes - sent).min(chunk.len());
                            let hdr = format!("{take:x}\r\n");
                            if stream.write_all(hdr.as_bytes()).await.is_err()
                                || stream.write_all(&chunk[..take]).await.is_err()
                                || stream.write_all(b"\r\n").await.is_err()
                            {
                                return Ok(());
                            }
                            sent += take;
                        }
                        let _ = stream.write_all(b"0\r\n\r\n").await;
                        let _ = stream.flush().await;
                        return Ok(());
                    }
                    MockFault::InvalidUtf8Body => {
                        let bad_bytes = vec![0xff, 0xfe, 0x80, 0x81];
                        write_response(
                            &mut stream,
                            200,
                            "OK",
                            "application/octet-stream",
                            &[],
                            &bad_bytes,
                        )
                        .await?;
                        continue;
                    }
                    _ => {}
                }

                let outcome = {
                    let guard = rt.buckets.lock().unwrap();
                    match guard.get(&bucket) {
                        None => Err((404, "NoSuchBucket", "Bucket does not exist")),
                        Some(objs) => match objs.get(&key) {
                            Some(data) => Ok(data.clone()),
                            None => Err((404, "NoSuchKey", "Key does not exist")),
                        },
                    }
                };
                match outcome {
                    Ok(data) => {
                        write_response(
                            &mut stream,
                            200,
                            "OK",
                            "text/plain; charset=utf-8",
                            &[],
                            &data,
                        )
                        .await?;
                    }
                    Err((status, code, msg)) => {
                        let xml = s3_error_xml(code, msg);
                        write_response(&mut stream, status, code, "application/xml", &[], &xml)
                            .await?;
                    }
                }
            }
            "DELETE" => {
                {
                    let mut guard = rt.buckets.lock().unwrap();
                    if let Some(objs) = guard.get_mut(&bucket) {
                        objs.remove(&key);
                    }
                }
                write_response(&mut stream, 204, "No Content", "text/plain", &[], b"").await?;
            }
            _ => {
                write_response(
                    &mut stream,
                    405,
                    "Method Not Allowed",
                    "text/plain",
                    &[],
                    b"",
                )
                .await?;
            }
        }
    }
    Ok(())
}
