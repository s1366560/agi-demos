use super::*;

#[test]
fn mcp_activation_flags_must_be_boolean_when_present() {
    let mut m = PluginManifestV2::new("sample", "Sample", "1.0.0", PluginRuntimeKind::Mcp);
    m.runtime.mcp_servers = vec![json!({"name":"legacy"})];
    m.validate().unwrap();
    m.runtime.mcp_servers.push(json!({
        "name":"scoped", "enabled":true, "required":true, "workspace_snapshot":true
    }));
    m.validate().unwrap();
    for flag in ["required", "enabled", "workspace_snapshot"] {
        for invalid in [json!("true"), json!("false"), json!(1), Value::Null] {
            m.runtime.mcp_servers[1][flag] = invalid;
            assert!(m.validate().is_err(), "accepted non-boolean {flag}");
        }
        m.runtime.mcp_servers[1][flag] = json!(false);
        m.validate().unwrap();
    }
    m.runtime.mcp_servers[1] = Value::Null;
    assert!(m.validate().is_err());
}

#[test]
fn settings_placement_and_patch_fields_are_optional_and_never_select_secrets() {
    let mut m = PluginManifestV2::new("sample", "Sample", "1.0.0", PluginRuntimeKind::WasmJs);
    let old = serde_json::to_value(&m.settings).unwrap();
    assert!(old.get("placement").is_none() && old.get("patch_fields").is_none());
    m.settings = serde_json::from_value(json!({
        "placement":"plugin", "patch_fields":["label"],
        "schema":{"properties":{
            "label":{"type":"string"},
            "key":{"type":"string", "writeOnly":true},
            "auth":{"type":"object","properties":{"password":{"format":"password"}}}
        }}
    }))
    .unwrap();
    m.validate().unwrap();
    for bad in [
        json!(["label", "label"]),
        json!(["key"]),
        json!(["missing"]),
        json!(["auth"]),
        json!(["auth.password"]),
    ] {
        m.settings.patch_fields = Some(serde_json::from_value(bad).unwrap());
        assert!(m.validate().is_err());
    }
    m.settings.patch_fields = None;
    m.settings.placement = Some("typo".into());
    assert!(m.validate().is_err());
}

#[test]
fn settings_secret_scope_cannot_be_patched_or_reference_other_secrets() {
    let mut m = PluginManifestV2::new("sample", "Sample", "1.0.0", PluginRuntimeKind::WasmJs);
    m.settings.schema = Some(json!({"properties":{
        "host":{"type":"string"},
        "key":{"type":"string","writeOnly":true,"x-secret-scope":["host"]}
    }}));
    m.validate().unwrap();
    m.settings.patch_fields = Some(vec!["host".into()]);
    assert!(m.validate().is_err());
    m.settings.patch_fields = None;
    for invalid in [
        json!([]),
        json!("host"),
        json!(["key"]),
        json!(["unknown"]),
        json!(["host", "host"]),
    ] {
        m.settings.schema.as_mut().unwrap()["properties"]["key"]["x-secret-scope"] = invalid;
        assert!(m.validate().is_err());
    }
}

#[test]
fn memory_limit_is_opt_in_for_schema_2_1_and_bounded() {
    let mut manifest =
        PluginManifestV2::new("memory", "Memory", "1.0.0", PluginRuntimeKind::WasmJs);
    let old = serde_json::to_value(&manifest).unwrap();
    assert!(old["runtime"]["limits"].get("max_memory_bytes").is_none());
    manifest.runtime.limits.max_memory_bytes = Some(1_048_576);
    assert!(manifest.validate().is_err());
    manifest.schema_version = PLUGIN_SCHEMA_VERSION_V2_1.into();
    for (size, valid) in [
        (1_048_575, false),
        (1_048_576, true),
        (16_777_216, true),
        (268_435_456, true),
        (268_435_457, false),
    ] {
        manifest.runtime.limits.max_memory_bytes = Some(size);
        assert_eq!(manifest.validate().is_ok(), valid);
    }
}

fn spec_with(read_only: bool, mutating: bool, elevated: bool) -> PluginToolSpec {
    PluginToolSpec {
        name: "t".into(),
        description: String::new(),
        input_schema: default_tool_schema(),
        read_only,
        mutating,
        elevated,
    }
}

#[test]
fn plugin_tool_spec_effective_risk_flags_truth_table_and_json_defaults() {
    // Explicit read_only only -> read_only.
    assert_eq!(
        spec_with(true, false, false).effective_risk_flags(),
        (true, false, false)
    );
    // Explicit mutating only -> workspace_write.
    assert_eq!(
        spec_with(false, true, false).effective_risk_flags(),
        (false, true, false)
    );
    // All other 6 combinations fail closed to elevated.
    assert_eq!(
        spec_with(false, false, false).effective_risk_flags(),
        (false, true, true)
    );
    assert_eq!(
        spec_with(false, false, true).effective_risk_flags(),
        (false, true, true)
    );
    assert_eq!(
        spec_with(false, true, true).effective_risk_flags(),
        (false, true, true)
    );
    assert_eq!(
        spec_with(true, true, false).effective_risk_flags(),
        (false, true, true)
    );
    assert_eq!(
        spec_with(true, false, true).effective_risk_flags(),
        (false, true, true)
    );
    assert_eq!(
        spec_with(true, true, true).effective_risk_flags(),
        (false, true, true)
    );

    let unannotated: PluginToolSpec =
        serde_json::from_value(json!({ "name": "unannotated" })).unwrap();
    assert_eq!(unannotated.effective_risk_flags(), (false, true, true));

    let ro: PluginToolSpec =
        serde_json::from_value(json!({ "name": "ro", "read_only": true })).unwrap();
    assert_eq!(ro.effective_risk_flags(), (true, false, false));

    let ws: PluginToolSpec =
        serde_json::from_value(json!({ "name": "ws", "mutating": true })).unwrap();
    assert_eq!(ws.effective_risk_flags(), (false, true, false));
}

#[test]
fn settings_scope_ordering_and_secret_field_detection() {
    assert!(SettingsScope::Global < SettingsScope::Tenant);
    assert!(SettingsScope::Tenant < SettingsScope::User);
    assert!(SettingsScope::User < SettingsScope::Workspace);

    let mut manifest = PluginManifestV2::new(
        "demo.secrets",
        "Secrets",
        "1.0.0",
        PluginRuntimeKind::WasmJs,
    );
    manifest.settings.secret_fields = vec!["explicit_secret".into(), "  ".into()];
    manifest.settings.schema = Some(json!({
        "type": "object",
        "properties": {
            "api_token": { "type": "string", "format": "password" },
            "webhook_key": { "type": "string", "secret": true },
            "signing_key": { "type": "string", "writeOnly": true },
            "prefix": { "type": "string" },
            "auth": {
                "type": "object",
                "properties": {
                    "client_secret": { "type": "string", "format": "password" },
                    "client_id": { "type": "string" }
                }
            }
        }
    }));
    manifest.settings.ui_schema = json!({
        "ui:order": ["prefix", "ui_pw"],
        "ui_pw": { "widget": "password" },
        "nested": {
            "pin": { "ui:widget": "password" }
        }
    });

    let detected = collect_secret_field_names(&manifest);
    assert!(detected.contains("explicit_secret"));
    assert!(detected.contains("api_token"));
    assert!(detected.contains("webhook_key"));
    assert!(detected.contains("signing_key"));
    assert!(detected.contains("auth.client_secret"));
    assert!(detected.contains("ui_pw"));
    assert!(detected.contains("nested.pin"));
    assert!(!detected.contains("prefix"));
    assert!(!detected.contains("auth.client_id"));
    assert_eq!(
        manifest.settings.effective_secret_fields().len(),
        detected.len()
    );
}

#[test]
fn client_extensions_are_explicit_and_validated() {
    let mut manifest =
        PluginManifestV2::new("probe", "Probe", "1.0.0", PluginRuntimeKind::NativeModule);
    manifest.events.publishes = serde_json::from_value(json!([{"topic":"probe.changed"}])).unwrap();
    assert!(!manifest.events.publishes[0].client_visible);
    manifest.routes = serde_json::from_value(json!([
        {"method":"GET","path":"/read"},
        {"method":"POST","path":"/tail","response_mode":"sse_stream"},
        {"method":"WS","path":"/ws/live","response_mode":"duplex_ws"}
    ]))
    .unwrap();
    assert_eq!(manifest.routes[0].response_mode, RouteResponseMode::Unary);
    manifest.projections =
        serde_json::from_value(json!([{"id":"summary","event_types":["count"]}])).unwrap();
    assert_eq!(manifest.projections[0].initial_state, json!({}));
    assert!(manifest.validate().is_ok());
    manifest.routes[1].response_mode = RouteResponseMode::DuplexWs;
    assert!(manifest.validate().is_err());
    manifest.routes[1].response_mode = RouteResponseMode::SseStream;
    manifest.projections.push(manifest.projections[0].clone());
    assert!(manifest.validate().is_err());
    manifest.projections.remove(1);
    manifest.projections[0].id = "foreign:key".into();
    assert!(manifest.validate().is_err());
    manifest.projections[0].id = "summary".into();
    manifest.projections[0].event_types.clear();
    assert!(manifest.validate().is_err());
}

#[test]
fn component_slots_are_canonical_scoped_and_cannot_import_private_paths() {
    let mut manifest =
        PluginManifestV2::new("demo", "Demo", "1.0.0", PluginRuntimeKind::Declarative);
    let slot: PluginUiSlotSpec = serde_json::from_value(json!({
        "id":"badge","title":"Demo","slot":"header.actions","renderer":"client_module",
        "entry":"ui/demo.mjs","scope":"session","export_name":"Badge"
    }))
    .unwrap();
    manifest.ui.slots.push(slot.clone());
    assert!(manifest.validate().is_err());
    manifest.schema_version = PLUGIN_SCHEMA_VERSION_V2_1.into();
    assert!(manifest.validate().is_ok());
    for entry in [
        "../secret.js",
        "ui/%2e%2e/secret.mjs",
        "/ui/other.js",
        "a.mjs?rev=x",
        "ui/index.html",
    ] {
        manifest.ui.slots[0].entry = Some(entry.into());
        assert!(manifest.validate().is_err(), "{entry}");
    }
    manifest.ui.slots[0] = slot.clone();
    for dep in [
        "../private",
        "https://example.org",
        "demo",
        "react/submodule",
        "@agistack/host",
    ] {
        manifest.ui.external_imports = vec![dep.into()];
        assert!(manifest.validate().is_err(), "{dep}");
    }
    manifest.ui.external_imports = vec!["react".into(), "demo.other".into()];
    assert!(manifest.validate().is_ok());
    manifest.ui.slots.push(slot);
    assert!(manifest.validate().is_err());
}

#[test]
fn sidebar_slots_bind_to_a_local_tab_and_validate_placement() {
    let mut m = PluginManifestV2::new("demo", "Demo", "1.0.0", PluginRuntimeKind::Declarative);
    m.schema_version = PLUGIN_SCHEMA_VERSION_V2_1.into();
    let body = json!({
        "slot":"rightbar.tab.body", "id":"console", "title":"Console",
        "renderer":"client_module", "entry":"ui/client.mjs", "scope":"session_maybe", "tab":{}
    });
    let mut title = body.clone();
    title.as_object_mut().unwrap().remove("tab");
    title["slot"] = json!("rightbar.tab.title");
    let mut guide = title.clone();
    guide["slot"] = json!("rightbar.guide");
    m.ui.slots = serde_json::from_value(json!([title, guide, body])).unwrap();
    m.validate().unwrap();
    let wire = serde_json::to_value(&m.ui.slots).unwrap();
    assert_eq!(wire[2]["tab"]["locations"], json!(["right"]));
    assert_eq!(wire[2]["tab"]["default_location"], "right");
    assert!(wire[0].get("tab").is_none());
    for (key, value) in [
        ("id", json!("other:console")),
        ("match_key", json!("*")),
        ("match_key", json!("other:console")),
        ("slot", json!("sidebar.header")),
        ("entry", Value::Null),
        ("scope", json!("root")),
        ("tab", json!({"locations":[]})),
        ("tab", json!({"locations":["right","right"]})),
        ("tab", json!({"locations":["bottom"]})),
        ("tab", json!({"default_location":"float"})),
    ] {
        let mut invalid = body.clone();
        invalid[key] = value;
        m.ui.slots = serde_json::from_value(json!([invalid])).unwrap();
        assert!(m.validate().is_err(), "{invalid}");
    }
    m.ui.slots = serde_json::from_value(json!([title])).unwrap();
    assert!(m.validate().is_err());
    m.ui.slots = serde_json::from_value(json!([guide])).unwrap();
    assert!(m.validate().is_err());
    let mut legacy = body;
    legacy.as_object_mut().unwrap().remove("tab");
    legacy["match_key"] = json!("files");
    m.ui.slots = serde_json::from_value(json!([legacy])).unwrap();
    m.validate().unwrap();
}

#[test]
fn layout_slots_require_a_root_client_module_owned_by_one_package() {
    let mut m = PluginManifestV2::new("demo", "Demo", "1.0.0", PluginRuntimeKind::Declarative);
    m.schema_version = PLUGIN_SCHEMA_VERSION_V2_1.into();
    let root = json!({
        "slot":"workspace.rightbar", "id":"workbench", "title":"Workbench",
        "renderer":"client_module", "entry":"ui/client.mjs", "scope":"root"
    });
    let mut bottom = root.clone();
    bottom["slot"] = json!("workspace.bottom");
    m.ui.slots = serde_json::from_value(json!([bottom, root])).unwrap();
    m.validate().unwrap();
    m.ui.slots.pop();
    assert!(m.validate().is_err());
    for (key, value) in [
        ("scope", json!("session")),
        ("entry", Value::Null),
        ("tab", json!({})),
        ("match_key", json!("*")),
    ] {
        let mut invalid = root.clone();
        invalid[key] = value;
        m.ui.slots = serde_json::from_value(json!([invalid])).unwrap();
        assert!(m.validate().is_err(), "{invalid}");
    }
}

#[test]
fn bundled_bytecode_has_a_portable_relative_path_and_requires_quickjs_source() {
    let mut m = PluginManifestV2::new("demo", "Demo", "1.0.0", PluginRuntimeKind::WasmJs);
    m.runtime.entry = Some("backend/entry.mjs".into());
    m.runtime.bytecode_entry = Some("backend/entry.qjsc".into());
    assert!(m.validate().is_err());
    m.schema_version = PLUGIN_SCHEMA_VERSION_V2_1.into();
    assert!(m.validate().is_ok());
    for invalid in [
        "/x.qjsc",
        "../x.qjsc",
        "a//x.qjsc",
        "ui/entry.mjs",
        "bad\\x.qjsc",
    ] {
        m.runtime.bytecode_entry = Some(invalid.into());
        assert!(m.validate().is_err());
    }
    m.runtime.bytecode_entry = Some("entry.qjsc".into());
    m.runtime.entry = None;
    assert!(m.validate().is_err());
    m.runtime.kind = PluginRuntimeKind::Declarative;
    m.runtime.entry = Some("entry.mjs".into());
    assert!(m.validate().is_err());
}

#[test]
fn parallel_is_opt_in_and_requires_schema_21() {
    let mut manifest = PluginManifestV2::new(
        "parallel",
        "Parallel",
        "1.0.0",
        PluginRuntimeKind::Declarative,
    );
    let mut wire = serde_json::to_value(&manifest).unwrap();
    assert!(wire["runtime"].get("parallel").is_none());
    wire["schema_version"] = json!("2.1");
    wire["runtime"]["parallel"] = json!(true);
    manifest = serde_json::from_value(wire.clone()).unwrap();
    manifest.validate().unwrap();
    assert_eq!(
        serde_json::to_value(&manifest).unwrap()["runtime"]["parallel"],
        true
    );
    manifest.schema_version = "2.0".into();
    assert!(manifest.validate().is_err());
    wire["runtime"]["parallel"] = json!("true");
    assert!(serde_json::from_value::<PluginManifestV2>(wire).is_err());
}

#[test]
fn notification_policy_requires_an_optional_capability_and_read_only_pending_source() {
    let spec = json!({
        "schema_version":"2.1", "id":"test.ui", "name":"Test", "version":"1.0.0",
        "runtime":{"kind":"declarative"}, "permissions":{"optional":["ui:notify"]},
        "ui":{"isolation":"sandbox", "notifications":{
            "types":["notice","action_required"], "actions":["open_record"],
            "reasons":["unconfirmed"], "pending_source":"/operations/pending-notices"
        }},
        "routes":[{"method":"GET","path":"/operations/{id}","permission":"test.ui:read"}]
    });
    let validate = |v| {
        serde_json::from_value::<PluginManifestV2>(v)
            .map_err(|e| e.to_string())
            .and_then(|manifest| manifest.validate())
    };
    validate(spec.clone()).unwrap();
    let mut missing_source = spec.clone();
    missing_source["ui"]["notifications"]
        .as_object_mut()
        .unwrap()
        .remove("pending_source");
    assert!(validate(missing_source.clone()).is_err());
    missing_source["ui"]["notifications"]["types"] = json!(["action_required"]);
    assert!(validate(missing_source.clone()).is_err());
    missing_source["ui"]["notifications"]["types"] = json!(["notice"]);
    validate(missing_source).unwrap();
    for (pointer, value) in [
        ("/schema_version", json!("2.0")),
        ("/permissions", json!({"required":["ui:notify"]})),
        ("/permissions/optional", json!(["ui:*"])),
        ("/permissions/optional", json!(["ui:notify", "ui:notify"])),
        ("/ui/isolation", json!("shared")),
        ("/ui/notifications/types", json!(["notice"])),
        ("/ui/notifications", json!([["notice"]])),
        ("/ui/notifications/pending_source", Value::Null),
        ("/ui/notifications/types", json!(["urgent"])),
        ("/ui/notifications/actions", json!(["execute"])),
        ("/ui/notifications/reasons", json!([])),
        ("/ui/notifications/pending_source", json!("/other/pending")),
        ("/ui/notifications/pending_source", json!("/operations/..")),
        ("/ui/notifications/pending_source", json!("/operations/%2f")),
        (
            "/ui/notifications/pending_source",
            json!("/operations/test?x=1"),
        ),
        ("/routes/0/method", json!("POST")),
        ("/routes/0/permission", json!("test.ui:write")),
        (
            "/routes/0",
            json!({"method":"GET","path":"/operations/{id}", "auth":"public"}),
        ),
        (
            "/ui/notifications",
            json!({"types":["notice"],"placement":"top"}),
        ),
    ] {
        let mut invalid = spec.clone();
        *invalid.pointer_mut(pointer).unwrap() = value.clone();
        assert!(validate(invalid).is_err(), "{pointer} = {value}");
    }
    let mut undeclared = spec;
    undeclared["ui"] = json!({});
    assert!(validate(undeclared.clone()).is_err());
    undeclared["permissions"] = json!({});
    validate(undeclared).unwrap();
}

#[test]
fn process_slots_require_a_client_module_and_exact_declared_slot_grants() {
    let mut wire = process_manifest();
    wire["ui"] = json!({"slots": [
        {"slot":"workspace.rightbar","id":"workbench","title":"Side","renderer":"client_module",
         "entry":"ui/client.mjs","export_name":"Side"},
        {"slot":"workspace.bottom","id":"workbench","title":"Bottom","renderer":"client_module",
         "entry":"ui/client.mjs","export_name":"Bottom"}
    ]});
    wire["permissions"]["required"] = json!([
        "route:register:/summary",
        "ui:client_module",
        "ui:slot:workspace.rightbar",
        "ui:slot:workspace.bottom"
    ]);
    let manifest: PluginManifestV2 = serde_json::from_value(wire.clone()).unwrap();
    manifest.validate().unwrap();

    for field in ["entry", "renderer"] {
        let mut bad = wire.clone();
        bad["ui"]["slots"][0].as_object_mut().unwrap().remove(field);
        assert!(serde_json::from_value::<PluginManifestV2>(bad)
            .unwrap()
            .validate()
            .is_err());
    }
    for grant in ["ui:slot:*", "ui:slot:workspace.*", "ui:slot:header.actions"] {
        let mut bad = manifest.clone();
        bad.permissions.optional.push(grant.into());
        assert!(bad.validate().is_err());
    }
    let mut bad = manifest.clone();
    bad.ui.slots[0].action_event = Some("handler".into());
    assert!(bad.validate().is_err());
    for index in [1, 2] {
        let mut bad = manifest.clone();
        bad.permissions.required.remove(index);
        assert!(bad.validate().is_err());
    }
}

fn process_manifest() -> Value {
    json!({
        "schema_version": "2.2",
        "id": "demo.reports", "name": "Reports", "version": "1.2.3",
        "runtime": {
            "kind": "wasm_module", "parallel": true, "entry": "backend/plugin.wasm",
            "execution": "process", "activation": "on_request"
        },
        "routes": [{"method": "GET", "path": "/summary"}],
        "permissions": {"required": ["route:register:/summary", "event:request:reports.read"]}
    })
}

#[test]
fn process_activation_is_a_paired_opt_in_and_does_not_change_legacy_wire_data() {
    let manifest: PluginManifestV2 = serde_json::from_value(process_manifest()).unwrap();
    manifest.validate().unwrap();
    assert!(manifest.runtime.is_process());
    let serialized = serde_json::to_value(&manifest).unwrap();
    assert_eq!(serialized["runtime"]["execution"], "process");
    assert_eq!(serialized["runtime"]["activation"], "on_request");
    for version in ["2.0", "2.1", "2.2"] {
        let mut legacy = PluginManifestV2::new("demo", "Demo", "1.0.0", PluginRuntimeKind::WasmJs);
        legacy.schema_version = version.into();
        legacy.validate().unwrap();
        assert!(!legacy.runtime.is_process());
        let wire = serde_json::to_value(legacy).unwrap();
        assert!(wire["runtime"].get("execution").is_none());
        assert!(wire["runtime"].get("activation").is_none());
    }
    for field in ["execution", "activation"] {
        let mut wire = process_manifest();
        wire["runtime"].as_object_mut().unwrap().remove(field);
        let partial: PluginManifestV2 = serde_json::from_value(wire.clone()).unwrap();
        assert!(partial.validate().is_err());
        for invalid in [json!(null), json!("unknown")] {
            wire["runtime"][field] = invalid;
            assert!(serde_json::from_value::<PluginManifestV2>(wire.clone()).is_err());
        }
    }
}

#[test]
fn process_runtime_only_accepts_independent_authenticated_unary_get_routes() {
    for (path, value) in [
        ("/schema_version", json!("2.1")),
        ("/runtime/kind", json!("wasm_js")),
        ("/runtime/parallel", json!(false)),
        ("/routes", json!([])),
        ("/routes/0/auth", json!("public")),
        ("/routes/0/auth", json!("optional")),
        ("/routes/0/method", json!("POST")),
        ("/routes/0/response_mode", json!("sse_stream")),
        ("/runtime/tools", json!([{"name":"read"}])),
        ("/runtime/mcp_servers", json!([{}])),
        ("/runtime/allowed_host_tools", json!(["read"])),
        ("/events", json!({"subscribes":[{"topic":"start"}]})),
        ("/events", json!({"handles":[{"topic":"query"}]})),
        ("/events", json!({"publishes":[{"topic":"event"}]})),
        ("/events", json!({"intercepts":[{"topic":"before"}]})),
        ("/assets", json!({"skills_dir":"skills"})),
        ("/settings", json!({"secret_fields":["token"]})),
        (
            "/settings",
            json!({"schema":{"properties":{"token":{"writeOnly":true}}}}),
        ),
        (
            "/projections",
            json!([{"id":"demo","event_types":["update"]}]),
        ),
        ("/provides", json!(["tool:undeclared"])),
        ("/permissions/required", json!([])),
    ] {
        let mut wire = process_manifest();
        let (parent, field) = path.rsplit_once('/').unwrap();
        wire.pointer_mut(parent).unwrap()[field] = value;
        let manifest: PluginManifestV2 = serde_json::from_value(wire.clone()).unwrap();
        assert!(manifest.validate().is_err(), "{wire}");
    }
    for key in ["required", "optional"] {
        for grant in [
            "event:request:host.service.demo",
            "event:request:host.session.document",
            "event:request:*",
            "event:request:",
            "storage:get",
            "secret:read",
            "route:register:*",
            "route:register:/undeclared",
            "ui:slot:header",
        ] {
            let mut wire = process_manifest();
            wire["permissions"][key] = json!(["route:register:/summary", grant]);
            let manifest: PluginManifestV2 = serde_json::from_value(wire).unwrap();
            assert!(manifest.validate().is_err(), "{key} {grant}");
        }
    }
}

#[test]
fn process_runtime_allows_optional_ui_notify_only_with_sandbox_notifications() {
    let mut wire = process_manifest();
    wire["ui"] = json!({
        "isolation": "sandbox",
        "notifications": { "types": ["notice"] }
    });
    wire["permissions"]["optional"] = json!(["ui:notify"]);
    let manifest: PluginManifestV2 = serde_json::from_value(wire.clone()).unwrap();
    manifest.validate().unwrap();

    // Never allow ui:notify in required permissions.
    let mut bad_required = wire.clone();
    bad_required["permissions"]["required"] = json!(["route:register:/summary", "ui:notify"]);
    bad_required["permissions"]["optional"] = json!([]);
    assert!(serde_json::from_value::<PluginManifestV2>(bad_required)
        .unwrap()
        .validate()
        .is_err());

    // Never allow optional ui:notify without ui.notifications + ui.isolation = sandbox.
    let mut bad_missing_ui = process_manifest();
    bad_missing_ui["permissions"]["optional"] = json!(["ui:notify"]);
    assert!(serde_json::from_value::<PluginManifestV2>(bad_missing_ui)
        .unwrap()
        .validate()
        .is_err());
}

#[test]
fn on_tool_requires_one_exact_event_contract_per_static_tool() {
    let source = json!({
        "schema_version":"2.2","id":"demo.tools","name":"Tools","version":"1.0.0",
        "runtime":{"kind":"wasm_module","entry":"backend/plugin.wasm","parallel":true,
            "activation":"on_tool","tools":[{"name":"count","description":"Count items"}]},
        "permissions":{"required":["event:intercept:tools.catalog","event:handle:tools.invoke.count"]},
        "provides":["tool:count"],
        "events":{"handles":[{"topic":"tools.invoke.count"}],"intercepts":[{"topic":"tools.catalog"}]}
    });
    let validate = |value| {
        serde_json::from_value::<PluginManifestV2>(value)
            .unwrap()
            .validate()
    };
    validate(source.clone()).unwrap();
    for (field, invalid) in [
        ("/schema_version", json!("2.1")),
        ("/runtime/parallel", json!(false)),
        ("/runtime/kind", json!("wasm_js")),
        ("/runtime/tools", json!([])),
        ("/runtime/tools/0/name", json!("*")),
        ("/provides/0", json!("tool:other")),
        ("/events/handles/0/topic", json!("tools.invoke.*")),
        ("/events/intercepts/0/topic", json!("tools.pipeline")),
        (
            "/permissions/required/1",
            json!("event:handle:tools.invoke.*"),
        ),
    ] {
        let mut bad = source.clone();
        *bad.pointer_mut(field).unwrap() = invalid;
        assert!(validate(bad).is_err(), "accepted {field}");
    }
    for (field, invalid) in [
        ("execution", json!("process")),
        ("mcp_servers", json!([{"enabled":true}])),
    ] {
        let mut bad = source.clone();
        bad["runtime"][field] = invalid;
        assert!(validate(bad).is_err(), "accepted {field}");
    }
    let mut bad = source.clone();
    bad["permissions"]["optional"] = json!(["event:request:host.service.tools"]);
    assert!(validate(bad).is_err());
    let mut bad = source.clone();
    bad["permissions"]["optional"] = json!(["ui:notify"]);
    assert!(validate(bad).is_err());
    let mut bad = source.clone();
    bad["ui"] = json!({"isolation": "sandbox"});
    assert!(validate(bad).is_err());
    let mut bad = source.clone();
    bad["events"]["subscribes"] = json!([{"topic":"startup"}]);
    assert!(validate(bad).is_err());
    let mut bad = source.clone();
    bad["runtime"]["tools"] = json!([source["runtime"]["tools"][0], source["runtime"]["tools"][0]]);
    assert!(validate(bad).is_err());
    let mut bad = source.clone();
    bad["events"]["intercepts"][0]["short_circuit"] = json!(true);
    assert!(validate(bad).is_err());
    let mut bad = source.clone();
    bad["runtime"]["tools"][0]["input_schema"] = json!(["not", "an", "object"]);
    assert!(validate(bad).is_err());

    let mut allowed = source.clone();
    allowed["permissions"]["required"] = json!([
        "event:intercept:tools.catalog",
        "event:handle:tools.invoke.count",
        "session:delegate:management",
        "event:request:host.plugins.market",
        "event:request:notes.read"
    ]);
    validate(allowed).unwrap();
}
