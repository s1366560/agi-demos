use super::*;

fn fixture(image_id: String) -> DuplexSpec {
    DuplexSpec {
        image_id,
        command: "/usr/local/bin/python3".into(),
        args: vec![
            "-u".into(),
            "-c".into(),
            r#"
import os,sys,pathlib
assert os.getuid()!=0
assert os.getcwd()=="/workspace"
assert len(pathlib.Path("/proc/net/route").read_text().splitlines()) == 1
assert "SECRET_KEY" not in os.environ
assert sorted(os.listdir("."))==["dir"]
assert pathlib.Path("dir/x").read_text() == "v1"
for line in sys.stdin:
    pathlib.Path("dir/x").write_text("v2")
    pathlib.Path("out").write_text(line)
    print("echo " + line, end="", flush=True)
"#
            .into(),
        ],
        env: vec![],
        network: false,
        writable: true,
        files: TextFiles::from([("dir/x".into(), "v1".into())]),
        timeout_ms: 15000,
        pids_limit: 32,
        memory_bytes: 80 * 1024 * 1024,
        nano_cpus: 500_000_000,
    }
}

#[tokio::test]
#[ignore = "requires local Docker and python:3.12-alpine"]
async fn real_duplex_snapshot_roundtrip_and_drop_cleanup() {
    let rt = DockerContainerRuntime::connect().await.unwrap();
    let image = rt.duplex_image_id("python:3.12-alpine").await.unwrap();
    let mut session = rt.open_duplex(fixture(image.clone())).await.unwrap();
    let meta = rt
        .docker
        .inspect_container(&session.id, None)
        .await
        .unwrap();
    assert!(meta
        .mounts
        .unwrap_or_default()
        .iter()
        .all(|m| m.typ == Some(bollard::models::MountPointTypeEnum::TMPFS)));
    assert_eq!(
        meta.host_config.unwrap().network_mode.as_deref(),
        Some("none")
    );
    session.send(b"in\n").await.unwrap();
    assert_eq!(session.receive().await.unwrap().unwrap(), b"echo in\n");
    let files = session.close(true).await.unwrap();
    assert_eq!(files["dir/x"], "v2");
    assert_eq!(files["out"], "in\n");
    assert!(rt
        .docker
        .inspect_container(&session.id, None)
        .await
        .is_err());
    let session = rt.open_duplex(fixture(image)).await.unwrap();
    let id = session.id.clone();
    drop(session);
    tokio::time::timeout(Duration::from_secs(7), async {
        while rt.docker.inspect_container(&id, None).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires local Docker and python:3.12-alpine"]
async fn real_duplex_reaper_respects_lease_and_watchdog_interrupts() {
    let rt = DockerContainerRuntime::connect().await.unwrap();
    let image = rt.duplex_image_id("python:3.12-alpine").await.unwrap();
    let spec = fixture(image.clone());
    let name = format!("agistack-duplex-{}", uuid::Uuid::new_v4());
    let config = rt.duplex_config(&spec, epoch_ms() - 1).unwrap();
    let expired = rt
        .docker
        .create_container(
            Some(CreateContainerOptions {
                name,
                platform: None,
            }),
            config,
        )
        .await
        .unwrap()
        .id;
    let mut cleanup = ContainerCleanupGuard::new(rt.docker.clone(), expired.clone(), 0);
    let mut session = rt.open_duplex(spec).await.unwrap();
    rt.reap_expired_duplex().await.unwrap();
    assert!(rt.docker.inspect_container(&expired, None).await.is_err());
    cleanup.cleanup_now().await;
    assert!(rt.docker.inspect_container(&session.id, None).await.is_ok());
    (session.interrupt())();
    tokio::time::timeout(Duration::from_secs(3), async {
        while rt.docker.inspect_container(&session.id, None).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    session.close(false).await.unwrap();
    let mut spec = fixture(image);
    spec.timeout_ms = 1000;
    let mut session = rt.open_duplex(spec).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while rt.docker.inspect_container(&session.id, None).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    session.close(false).await.unwrap();
}
