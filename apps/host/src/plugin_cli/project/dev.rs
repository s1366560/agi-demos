//! Rebuild locally and submit the verified artifact through the normal install
//! task queue. Only a host on this machine can open the private temporary file.
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, SystemTime};

use agistack_api::contracts_plugins::{
    PluginInspectDto, PluginInspectRequest, PluginInstallRequestDto, PluginTaskDto,
};
use agistack_net_guard::{
    read_response_json_strict, reqwest,
    url::{Host, Url},
    NetGuardPolicy, ValidatedHttpClient,
};
use tokio::time::sleep;

use super::super::{pack, prepare_bytecode};
use super::{build, io, visit};

const INVALID_HOST: &str = "plugin dev requires a loopback HTTP(S) origin without credentials";

fn local_origin(raw: &str) -> Result<Url, String> {
    let mut url = Url::parse(raw).map_err(|_| INVALID_HOST)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(INVALID_HOST.into());
    }
    match url.host() {
        Some(Host::Ipv4(ip)) if ip.is_loopback() => {}
        Some(Host::Ipv6(ip)) if ip.is_loopback() => {}
        Some(Host::Domain("localhost")) => {
            url.set_host(Some("127.0.0.1")).map_err(io)?;
        }
        _ => return Err(INVALID_HOST.into()),
    }
    Ok(url)
}

async fn fetch<T: serde::de::DeserializeOwned>(req: reqwest::RequestBuilder) -> Result<T, String> {
    let req = match std::env::var("AGISTACK_API_TOKEN") {
        Ok(token) => req.bearer_auth(token),
        Err(_) => req,
    };
    let response = req.send().await.map_err(io)?;
    if !response.status().is_success() {
        return Err(format!("host returned HTTP {}", response.status()));
    }
    read_response_json_strict(response, 1024 * 1024)
        .await
        .map_err(io)
}

fn compile(dir: &Path) -> Result<(tempfile::TempDir, String, String, String), String> {
    let stage = tempfile::tempdir().map_err(io)?;
    let package = tempfile::tempdir().map_err(io)?;
    let manifest = build(dir, stage.path(), false)?;
    prepare_bytecode(stage.path(), &manifest)?;
    pack(stage.path(), package.path(), &manifest)?;
    let path = package
        .path()
        .join(format!("{}-{}.agipkg", manifest.id, manifest.version));
    let spec = path
        .canonicalize()
        .map_err(io)?
        .to_str()
        .ok_or("package path must be UTF-8")?
        .to_owned();
    Ok((package, spec, manifest.id, manifest.version))
}

async fn deploy(dir: &Path, host: &Url, accept_risk: bool) -> Result<(), String> {
    let root = dir.to_owned();
    let (_package, spec, id, version) = tokio::task::spawn_blocking(move || compile(&root))
        .await
        .map_err(io)??;
    let guard = ValidatedHttpClient::new(NetGuardPolicy::strict().with_allow_loopback(true));
    let (client, origin) = guard.prepare_url(host.as_str()).await.map_err(io)?;
    // Bind the installation to the host's preview of both contents and trust.
    let inspect = origin.join("/api/v1/plugins/inspect").map_err(io)?;
    let report: PluginInspectDto = fetch(
        client
            .post(inspect)
            .json(&PluginInspectRequest { spec: spec.clone() }),
    )
    .await?;
    if !report.entries_valid || report.id != id || report.version != version {
        return Err("host preview did not match the local build".into());
    }
    let digest = report
        .package_sha256
        .ok_or("host preview lacks an install binding")?;
    let url = origin.join("/api/v1/plugins/install").map_err(io)?;
    let request = PluginInstallRequestDto {
        allow_notifications: None,
        session_document_migration: None,
        ui_module_migration: None,
        spec,
        expected_sha256: Some(digest),
        allow_incompatible: false,
        accept_risk,
        risk_reason: accept_risk.then(|| "Explicitly accepted local development build".to_owned()),
    };
    let mut current: PluginTaskDto = fetch(client.post(url).json(&request)).await?;
    let mut poll = origin.join("/api/v1/plugins/tasks/").map_err(io)?;
    poll.path_segments_mut()
        .map_err(|_| INVALID_HOST)?
        .pop_if_empty()
        .push(&current.id);
    loop {
        match current.status.as_str() {
            "done" => return Ok(()),
            "pending" | "running" => {
                sleep(Duration::from_millis(200)).await;
                current = fetch(client.get(poll.clone())).await?;
            }
            _ => return Err("host rejected installation, check the local plugin task log".into()),
        }
    }
}

fn changes(dir: &Path) -> Result<BTreeMap<String, (SystemTime, u64)>, String> {
    let mut files = BTreeMap::new();
    visit(dir, dir, &mut |path, key| {
        let meta = path.metadata().map_err(io)?;
        files.insert(key.to_owned(), (meta.modified().map_err(io)?, meta.len()));
        Ok(())
    })?;
    Ok(files)
}

pub(super) async fn watch(
    dir: &Path,
    host: &str,
    once: bool,
    accept_risk: bool,
) -> Result<(), String> {
    let origin = local_origin(host)?;
    let mut previous = None;
    loop {
        let files = changes(dir)?;
        if previous.as_ref() != Some(&files) {
            previous = Some(files);
            let result =
                tokio::time::timeout(Duration::from_secs(180), deploy(dir, &origin, accept_risk))
                    .await
                    .map_err(|_| "plugin dev timed out")?;
            if once {
                return result;
            }
            match result {
                Ok(()) => println!("Installed. Watching for changes."),
                Err(e) => eprintln!("Development build failed: {e}"),
            }
        }
        tokio::select! {
            _ = sleep(Duration::from_millis(450)) => {},
            _ = tokio::signal::ctrl_c() => return Ok(()),
        }
    }
}
