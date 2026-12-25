//! DSH helper IPC. The fixture has no desktop access or permission prompts.
use agistack_adapters_cua::{
    CuaClient, CuaPermissionStore, CuaProvider, CuaProviderRegistry, DshCuaEngine, DshCuaRequest,
    HelperCuaProvider,
};
use agistack_cua_contracts::{CuaPermissionStatus, CuaSystemPermission};
use serde_json::json;
use std::{sync::Arc, time::Duration};

const HELPER: &str = r#"
import sys, struct, json, hmac, hashlib, os
def capabilities():
    return {'accessibility': False, 'screenRecording': False, 'systemInput': False,
            'responsibleProcess': {'name': 'Fixture', 'pid': os.getpid(),
                'parentPid': os.getppid(), 'path': sys.executable},
            'recoveryGuidance': 'Grant permission to the test fixture.'}
while True:
    length = sys.stdin.buffer.read(4)
    if not length: break
    request = json.loads(sys.stdin.buffer.read(struct.unpack('<I', length)[0]))
    method, p = request['method'], request['params']
    if method == 'initialize':
        proof = hmac.new(p['secret'].encode(), p['nonce'].encode(), hashlib.sha256).hexdigest()
        result = dict(proof=proof, nonce=p['nonce'], server_api_version=p['client_api_version'])
    elif method == 'begin_session':
        result = dict(input_generation='fixture',input_mode=p['input_mode'])
    elif method == 'getCapabilities':
        result = capabilities()
    elif method == 'requestPermission':
        result = capabilities()
        result['screenRecording'] = p['permission'] == 'screen_recording' and p['locale'] == 'zh-CN'
    elif method == 'openSettings':
        result = dict(opened=p['permission'] == 'accessibility' and p['locale'] == 'en')
    elif method == 'getApp':
        result = dict(appId=p['selector'], appHandle='h', appName='Fixture')
    elif method == 'releaseHeldInputs':
        result = dict(released=0)
    elif method == 'end_session':
        result = dict(stopped=True)
    else:
        raise AssertionError('unexpected method')
    payload = json.dumps(dict(jsonrpc='2.0',id=request['id'],result=result)).encode()
    sys.stdout.buffer.write(struct.pack('<I',len(payload)) + payload)
    sys.stdout.buffer.flush()
"#;

fn helper() -> (Arc<CuaClient>, Arc<HelperCuaProvider>) {
    let client = Arc::new(
        CuaClient::builder()
            .helper_path("python3")
            .helper_args(["-c", HELPER])
            .request_timeout(Duration::from_secs(3))
            .build(),
    );
    let provider = Arc::new(HelperCuaProvider::new(
        client.clone(),
        Some("python3".into()),
    ));
    (client, provider)
}

#[tokio::test]
async fn permission_actions_use_native_helper_and_reject_noop_responses() {
    let (client, provider) = helper();
    let status = provider.system_status().await;
    let responsible = status.responsible_process.unwrap();
    assert_eq!(responsible.name, "Fixture");
    assert_ne!(responsible.pid.unwrap(), std::process::id());
    assert_eq!(responsible.parent_pid, Some(std::process::id()));
    assert!(status.recovery_guidance.is_some());
    assert_eq!(status.supports_system_input, Some(false));
    assert_eq!(status.screen_recording, CuaPermissionStatus::Denied);
    let prompt = provider
        .request_permission(CuaSystemPermission::ScreenRecording, "zh-CN")
        .await
        .unwrap();
    assert_eq!(prompt.screen_recording, CuaPermissionStatus::Granted);
    provider
        .open_settings(CuaSystemPermission::Accessibility, "en")
        .await
        .unwrap();
    assert!(provider
        .open_settings(CuaSystemPermission::ScreenRecording, "en")
        .await
        .is_err());
    client.shutdown().await;
}

#[tokio::test]
async fn missing_helper_has_no_process_and_cannot_prompt_or_open_settings() {
    let provider = HelperCuaProvider::new(Arc::new(CuaClient::builder().build()), None);
    let status = provider.system_status().await;
    assert!(!status.helper_available);
    assert_eq!(status.supports_system_input, None);
    assert!(status.responsible_process.is_none());
    assert!(provider
        .request_permission(CuaSystemPermission::Accessibility, "en")
        .await
        .is_err());
    assert!(provider
        .open_settings(CuaSystemPermission::Accessibility, "en")
        .await
        .is_err());
}

#[tokio::test]
async fn system_input_requires_native_support_and_reset_retires_native_session() {
    let (client, provider) = helper();
    let reg = Arc::new(CuaProviderRegistry::new());
    reg.register(provider.provider_name(), provider.clone())
        .unwrap();
    let engine = DshCuaEngine::new(reg, Arc::new(CuaPermissionStore::in_memory()), "")
        .with_unattended_consent(true);
    engine.set_system_input_blocked(false).unwrap();
    let caps = engine
        .execute(
            "s",
            &DshCuaRequest {
                method: "getCapabilities".into(),
                params: json!({}),
            },
        )
        .await
        .unwrap();
    assert_eq!(caps["systemInput"], false);
    engine
        .execute(
            "s",
            &DshCuaRequest {
                method: "getApp".into(),
                params: json!({"selector":"com.example.App"}),
            },
        )
        .await
        .unwrap();
    let result = engine
        .execute(
            "s",
            &DshCuaRequest {
                method: "click".into(),
                params: json!({"appHandle":"h","x":1,"y":1,"useSystemInput":true}),
            },
        )
        .await;
    assert_eq!(result.unwrap_err().code, "UNSUPPORTED_OPERATION");
    assert!(client.current_input_generation("s").is_some());
    engine.reset_session("s").await.unwrap();
    assert!(client.current_input_generation("s").is_none());
    client.shutdown().await;
}
