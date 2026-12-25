//! Capture the SDK's actual HTTP request to a disposable loopback endpoint.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};

use agistack_storage_s3::{
    prepared_spill_objects::{PreparedSpillObjects, PutSpillObject},
    S3ObjectStore,
};
use aws_sdk_s3::{
    config::{BehaviorVersion, Credentials, Region},
    Client,
};

const KEY: &str = "/test-bucket/agistack-spills/v1/t/p/a/s/spill";
const ORIGINAL: &str = "存档内容";

fn receive(listener: TcpListener, messages: &[(&str, &str, &str)]) {
    listener.set_nonblocking(true).unwrap();
    for (method, status, body) in messages {
        let limit = Instant::now() + Duration::from_secs(10);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < limit =>
                {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("expected {method}: {error}"),
            }
        };
        // macOS can inherit O_NONBLOCK from the listener. The reader below
        // must wait for the request headers, even when accept wins the race.
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut request = line.split_whitespace();
        assert_eq!(request.next(), Some(*method), "{line:?}");
        assert_eq!(
            request.next().and_then(|target| target.split('?').next()),
            Some(KEY),
            "{line:?}"
        );
        assert!(request.next().unwrap().starts_with("HTTP/"));
        let mut conditional = false;
        let mut length = 0;
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            if name.eq_ignore_ascii_case("If-None-Match") {
                assert_eq!(value.trim(), "*");
                conditional = true;
            }
            if name.eq_ignore_ascii_case("Content-Length") {
                length = value.trim().parse().unwrap();
            }
            if name.eq_ignore_ascii_case("Expect") && value.trim() == "100-continue" {
                stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").unwrap();
            }
        }
        let mut body_bytes = vec![0; length];
        reader.read_exact(&mut body_bytes).unwrap();
        assert_eq!(conditional, *method == "PUT");
        if *method == "PUT" {
            assert_eq!(body_bytes, ORIGINAL.as_bytes());
        }
        let mime = if status.starts_with('4') {
            "application/xml"
        } else {
            "text/plain"
        };
        write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: {mime}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    }
}

fn host() -> (TcpListener, PreparedSpillObjects) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let config = aws_sdk_s3::config::Builder::new()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new("us-east-1"))
        .credentials_provider(Credentials::new(
            "fixture",
            "fixture-secret",
            None,
            None,
            "fixture",
        ))
        .force_path_style(true)
        .endpoint_url(endpoint)
        .build();
    let transport = PreparedSpillObjects::bind_authorized_scope(
        S3ObjectStore::new(Client::from_conf(config), "test-bucket"),
        "t",
        "p",
        "a",
        "s",
    )
    .unwrap();
    (listener, transport)
}

#[tokio::test]
async fn sdk_sends_conditional_header_and_confirms_exact_existing_bytes() {
    let (listener, transport) = host();
    let server = thread::spawn(move || {
        receive(
            listener,
            &[
                ("PUT", "200 OK", ""),
                (
                    "PUT",
                    "412 Precondition Failed",
                    "<Error><Code>PreconditionFailed</Code></Error>",
                ),
                ("GET", "200 OK", ORIGINAL),
                (
                    "PUT",
                    "412 Precondition Failed",
                    "<Error><Code>PreconditionFailed</Code></Error>",
                ),
                ("GET", "200 OK", "不同内容"),
            ],
        )
    });
    assert_eq!(
        transport.put_once("spill", ORIGINAL).await.unwrap(),
        PutSpillObject::Created
    );
    assert_eq!(
        transport.put_once("spill", ORIGINAL).await.unwrap(),
        PutSpillObject::Identical
    );
    assert!(transport
        .put_once("spill", ORIGINAL)
        .await
        .unwrap_err()
        .to_string()
        .contains("immutable spill object conflict"));
    server.join().unwrap();
}

#[tokio::test]
async fn uncertain_conflict_does_not_claim_success_or_fall_back_to_overwrite() {
    let (listener, transport) = host();
    let server = thread::spawn(move || {
        receive(
            listener,
            &[(
                "PUT",
                "409 Conflict",
                "<Error><Code>ConditionalRequestConflict</Code></Error>",
            )],
        )
    });
    let error = transport.put_once("spill", ORIGINAL).await.unwrap_err();
    assert!(error
        .to_string()
        .contains("conditional spill object write unavailable"));
    server.join().unwrap();
}
