use super::*;
use agistack_plugin_abi::{CallContext, PluginManifestV2, PluginRuntimeKind};
use serde_json::json;

#[derive(Default)]
struct Sample {
    count: usize,
}

#[crate::async_trait(?Send)]
impl AgiStackPlugin for Sample {
    fn manifest() -> PluginManifestV2 {
        PluginManifestV2::new(
            "sample.guest",
            "Sample",
            "0.1.0",
            PluginRuntimeKind::NativeModule,
        )
    }

    async fn activate(&mut self, host: &GuestHostApi) -> Result<(), PluginError> {
        if !host.settings_get()["enabled"].as_bool().unwrap_or(false) {
            return Err(PluginError::new("disabled", "disabled"));
        }
        self.count += 1;
        Ok(())
    }

    async fn handle_tool(
        &self,
        tool: &str,
        args: Value,
        ctx: CallContext,
        host: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        Ok(json!([
            self.count,
            tool,
            args,
            ctx.user_id,
            host.settings_get()
        ]))
    }
}

fn split(buffer: u64) -> (u32, u32) {
    ((buffer >> 32) as u32, buffer as u32)
}

fn read(buffer: u64) -> Result<Value, PluginError> {
    let (ptr, len) = split(buffer);
    let output = memory::decode(ptr, len).unwrap();
    memory::deallocate(ptr, len);
    output
}

fn send(value: Value, call: impl FnOnce(u32, u32) -> u64) -> Result<Value, PluginError> {
    let (ptr, len) = split(memory::encode(&value));
    let result = read(call(ptr, len));
    memory::deallocate(ptr, len);
    result
}

#[test]
fn activation_is_transactional_and_dispose_drops_state() {
    let instance = Instance::<Sample>::empty();
    let invoke = |kind, value| send(value, |ptr, len| instance.invoke(kind, ptr, len));
    let activate = |value| send(value, |ptr, len| instance.activate(ptr, len));

    assert_eq!(invoke(1, json!({})).unwrap_err().code, "inactive");
    assert_eq!(activate(json!({})).unwrap_err().code, "disabled");
    assert_eq!(invoke(1, json!({})).unwrap_err().code, "inactive");
    let settings = json!({"enabled":true});
    assert_eq!(activate(settings.clone()).unwrap(), Value::Null);
    assert_eq!(
        activate(settings.clone()).unwrap_err().code,
        "already_active"
    );
    let tool =
        json!({"tool":"echo","args":12,"ctx":{"tenant_id":"t","user_id":"u","role":"admin"}});
    assert_eq!(
        invoke(1, tool).unwrap(),
        json!([1, "echo", 12, "u", settings])
    );
    let projection = json!({"projection_id":"summary","state":[1],"event":{}});
    assert_eq!(invoke(4, projection).unwrap(), json!([1]));
    assert_eq!(invoke(99, json!({})).unwrap_err().code, "invalid_kind");
    assert_eq!(invoke(3, json!({})).unwrap_err().code, "invalid_input");
    instance.dispose();
    assert_eq!(invoke(2, json!({})).unwrap_err().code, "inactive");
    assert!(activate(settings).is_ok());
}

#[test]
fn accepts_only_owned_buffers_at_exact_size() {
    assert_eq!(memory::allocate(0), 0);
    assert_eq!(memory::allocate(u32::MAX), 0);
    let (ptr, len) = split(memory::encode(&json!([1])));
    memory::deallocate(ptr, len - 1);
    assert!(memory::decode::<Value>(ptr + 1, len).is_err());
    assert!(memory::decode::<Value>(ptr, len - 1).is_err());
    assert_eq!(memory::decode::<Value>(ptr, len).unwrap(), json!([1]));
    memory::deallocate(ptr, len);
    memory::deallocate(ptr, len);
    assert!(memory::decode::<Value>(ptr, len).is_err());
    let instance = Instance::<Sample>::empty();
    assert_eq!(
        read(instance.activate(ptr, len)).unwrap_err().code,
        "invalid_buffer"
    );
}

#[test]
fn callback_consumes_its_own_response_exactly_once() {
    let reply = Ok::<_, PluginError>(json!(17));
    let old = memory::encode(&reply);
    assert!(memory::host_response(|| old).is_err());
    assert_eq!(read(old).unwrap(), json!(17));

    let mut returned = 0;
    let response = memory::host_response(|| {
        returned = memory::encode(&reply);
        returned
    });
    assert_eq!(response.unwrap(), json!(17));
    let (ptr, len) = split(returned);
    assert!(memory::decode::<Value>(ptr, len).is_err());
    let error = PluginError::new("denied", "permission missing");
    let denied = Err::<Value, _>(error.clone());
    assert_eq!(
        memory::host_response(|| memory::encode(&denied)),
        Err(error)
    );
}
