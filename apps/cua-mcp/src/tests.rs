//! Real QuickJS-NG with a deterministic in-process desktop provider.
use super::*;
use agistack_adapters_cua::MockCuaProvider;

struct UncertainClick(MockCuaProvider);

#[async_trait]
impl CuaProvider for UncertainClick {
    fn provider_name(&self) -> &str {
        self.0.provider_name()
    }
    fn platform(&self) -> &str {
        self.0.platform()
    }
    async fn system_status(&self) -> agistack_cua_contracts::CuaSystemPermissionStateDto {
        self.0.system_status().await
    }
    async fn dispatch(
        &self,
        session_id: &str,
        req: &DshCuaRequest,
    ) -> Result<Value, agistack_adapters_cua::DshCuaError> {
        let value = self.0.dispatch(session_id, req).await?;
        if req.method == "click" {
            return Err(agistack_adapters_cua::DshCuaError::new(
                "NATIVE_HELPER_ERROR",
                "ax_press_failed",
            ));
        }
        Ok(value)
    }
}

#[tokio::test]
async fn caught_uncertain_click_blocks_further_writes_and_releases_inputs() {
    let mock = Arc::new(UncertainClick(MockCuaProvider::default()));
    let state = server_for(mock.clone());
    let code = r#"
        const app = await cua.getApp("com.demo.Notes");
        const win = await app.getWindow("win-1");
        await win.sendKeyEvent("Shift", "down");
        try { await win.click([1,2]); } catch (_) {}
        await win.getScreenshot();
        try { await win.click([1,2]); } catch (_) {}
        try { await win.typeText("must not run"); } catch (_) {}
        return "ignored";
    "#;
    let rpc = handle_rpc(
        &state,
        json!(1),
        "tools/call",
        json!({
            "name":TOOL_CUA_RUN_CODE, "arguments":{"code":code}
        }),
    )
    .await;
    let result = &rpc["result"];
    assert_eq!(result["isError"], true, "{result}");
    assert!(result["content"][0]["text"]
        .as_str()
        .unwrap()
        .starts_with("CUA_OUTCOME_UNKNOWN:"));
    let methods = mock.0.dispatched_methods();
    assert_eq!(methods.iter().filter(|m| *m == "click").count(), 1);
    assert!(!methods.iter().any(|m| m == "typeText"));
    assert!(methods.iter().any(|m| m == "screenshot"));
    assert_eq!(methods.last().unwrap(), "releaseHeldInputs");
    assert!(state
        .engine
        .sessions
        .held_inputs(&state.session_id)
        .is_empty());
    run(
        &state,
        r#"
        const app = await cua.getApp("com.demo.Notes");
        await app.typeText("separate program");
    "#,
    )
    .await;
    assert_eq!(mock.0.dispatched_methods().last().unwrap(), "typeText");
}

#[tokio::test]
async fn failed_program_warns_about_writes_without_hiding_the_original_error() {
    let state = server_for(Arc::new(UncertainClick(MockCuaProvider::default())));
    let setup = r#"
        const app = await cua.getApp("com.demo.Notes");
        const win = await app.getWindow("win-1");
    "#;
    for (body, reason, unknown) in [
        (
            "await win.getScreenshot(); throw new Error('read error');",
            "read error",
            false,
        ),
        (
            "await win.typeText('changed'); throw new Error('after write');",
            "after write",
            true,
        ),
        ("await win.click([1,2]);", "ax_press_failed", true),
        (
            "try { await win.click([1,2]); } catch (_) { throw new Error('rethrown'); }",
            "rethrown",
            true,
        ),
    ] {
        let err = call_tool(
            &state,
            TOOL_CUA_RUN_CODE,
            json!({"code":format!("{setup}\n{body}")}),
        )
        .await
        .unwrap_err();
        assert!(err.contains(reason), "{err}");
        assert_eq!(err.starts_with("CUA_OUTCOME_UNKNOWN:"), unknown, "{err}");
    }
}

fn server_for(provider: Arc<dyn CuaProvider>) -> ServerState {
    let registry = Arc::new(CuaProviderRegistry::new());
    registry.register("cua-mock", provider).unwrap();
    let permissions = Arc::new(CuaPermissionStore::in_memory());
    let engine = DshCuaEngine::new(registry, permissions, "").with_unattended_consent(true);
    ServerState {
        engine: Arc::new(engine),
        ptc: Arc::new(WasmtimePtcRuntime::new()),
        session_id: "mock-session".into(),
    }
}

fn mock_server() -> (ServerState, Arc<MockCuaProvider>) {
    let mock = Arc::new(MockCuaProvider::default());
    (server_for(mock.clone()), mock)
}

async fn run(state: &ServerState, code: &str) -> Value {
    call_tool(state, TOOL_CUA_RUN_CODE, json!({"code": code}))
        .await
        .unwrap()
}

#[tokio::test]
async fn element_ids_are_scoped_to_the_observed_window_or_app() {
    let (state, mock) = mock_server();
    let result = run(
        &state,
        r#"
        const app = await cua.getApp("com.demo.Notes");
        const first = await app.getWindow("win-1");
        const second = await app.getWindow("win-2");
        await first.getAccessibilityTree();
        for (const target of [app, second]) {
          try { await target.invoke("el-1"); } catch (error) { inspect(error.message); }
        }
        await first.invoke("el-1");
        await app.getAccessibilityTree();
        try { await first.click("el-1"); } catch (error) { inspect(error.message); }
        await app.setValue("el-2","ok");
    "#,
    )
    .await;
    let inspected = result["output"]["inspected"].as_array().unwrap();
    assert_eq!(inspected.len(), 3);
    assert!(inspected
        .iter()
        .all(|msg| msg.as_str().unwrap().contains("getAccessibilityTree")));
    let methods = mock.dispatched_methods();
    assert_eq!(methods.iter().filter(|m| *m == "invoke").count(), 1);
    assert!(!methods.iter().any(|m| m == "click"));
}

#[tokio::test]
async fn invalid_arguments_cannot_turn_into_valid_input_actions() {
    let (state, mock) = mock_server();
    let result = run(
        &state,
        r#"
        const app = await cua.getApp("com.demo.Notes");
        const win = await app.getWindow("win-1");
        for (const action of [
          () => win.click([1,2], { clickCount: 0 }),
          () => win.click([2,3], { mouseButton: "" }),
          () => win.click([3]),
          () => win.drag([3,4], [5,6,7]),
          () => win.pressKey("a", "command"),
          () => win.click([1,2], { modifiers: "shift" }),
          () => win.scroll({x:0,y:10,deltaLinesX:NaN,deltaLinesY:1}),
          () => win.mouseMove({x:1,y:2}),
          () => win.click([1,2], "right"),
          () => win.click([1,2], { button: "right" }),
          () => win.drag([1,2], [3,4], { useSysteminput: true }),
          () => win.toggleMouse("left", "down", "background"),
          () => win.click([1,2], { useSystemInput: true })
        ]) {
          try { await action(); } catch (error) { inspect(error.message); }
        }
        return await win.click([1,2], { useSystemInput: false });
    "#,
    )
    .await;
    assert_eq!(result["output"]["inspected"].as_array().unwrap().len(), 13);
    assert_eq!(result["output"]["result"]["dispatched"], true);
    let methods = mock.dispatched_methods();
    assert_eq!(
        methods.iter().filter(|method| *method == "click").count(),
        1
    );
    assert!(!methods
        .iter()
        .any(|m| matches!(m.as_str(), "drag" | "mouseMove" | "scroll" | "pressKey")));
}

#[tokio::test]
async fn returns_selected_results_without_duplicating_native_payloads_in_records() {
    let (state, _) = mock_server();
    let result = run(
        &state,
        r#"
        const app = await cua.getApp("com.demo.Notes");
        const win = await app.getWindow("win-1");
        const tree = await win.getAccessibilityTree();
        inspect(tree.includes("Submit"));
        await win.typeText("private-fixture-sentinel");
        const shot = await win.getScreenshot();
        return shot.width;
    "#,
    )
    .await;
    assert_eq!(result["output"], json!({"inspected":[true],"result":1280}));
    let records = result["tool_records"].as_array().unwrap();
    assert!(records
        .iter()
        .any(|r| r["arguments"]["method"] == "getState" && r["is_error"] == false));
    let wire = result.to_string();
    for text in ["Submit", "private-fixture-sentinel", "/tmp/mock-screenshot"] {
        assert!(
            !wire.contains(text),
            "unexpected raw value in records: {text}"
        );
    }
}

#[tokio::test]
async fn truncated_screenshot_results_never_echo_an_unusable_payload() {
    let (state, _) = mock_server();
    let result = run(
        &state,
        r#"
        const app = await cua.getApp("com.demo.Notes");
        const win = await app.getWindow("win-1");
        inspect(await win.getScreenshot());
        return "x".repeat(70000);
    "#,
    )
    .await;
    assert_eq!(result["output_truncated"], true);
    assert!(result["output"].get("preview").is_none());
    assert!(result["output"]["message"]
        .as_str()
        .unwrap()
        .contains("screenshot"));
}

#[tokio::test]
async fn abort_releases_held_input_but_successful_runs_can_retain_it_until_reset() {
    let (state, mock) = mock_server();
    let code = r#"
        const app = await cua.getApp("com.demo.Notes");
        const win = await app.getWindow("win-1");
        await win.sendKeyEvent("Shift", "down");
        await win.toggleMouse("left", "down");
    "#;
    let aborted = format!("{code} throw new Error('abort-test');");
    let err = call_tool(&state, TOOL_CUA_RUN_CODE, json!({"code":aborted}))
        .await
        .unwrap_err();
    assert!(err.starts_with("CUA_OUTCOME_UNKNOWN:"));
    assert!(err.contains("abort-test"));
    assert!(state
        .engine
        .sessions
        .held_inputs(&state.session_id)
        .is_empty());
    assert!(mock
        .dispatched_methods()
        .contains(&"releaseHeldInputs".into()));
    let success = run(&state, code).await;
    assert_eq!(success["held_inputs"].as_array().unwrap().len(), 2);
    let reset = call_tool(&state, TOOL_CUA_RESET, json!({})).await.unwrap();
    assert_eq!(reset["released_held_inputs"], 2);
    assert!(state
        .engine
        .sessions
        .held_inputs(&state.session_id)
        .is_empty());
}

#[tokio::test]
async fn full_object_api_with_mock_provider_stays_within_one_program_budget() {
    let (state, mock) = mock_server();
    let result = run(
        &state,
        r#"
        const state = await cua.getState();
        const caps = await cua.getCapabilities();
        const matches = await cua.findApps("Notes");
        const app = await cua.getApp(matches[0].id);
        await app.launch();
        await app.activate();
        const win = await app.getWindow((await app.getWindows())[0].windowId);
        await win.show();
        await win.getAccessibilityTree({ maxElements: 8, showDiff: false });
        const shot = await win.getScreenshot();
        const action = (await win.listActions("el-1"))[0];
        await win.getActionSchema(action);
        await win.performAction("el-1", action);
        await win.invoke("el-1");
        await win.setValue("el-2", "中文 Café");
        await win.selectText("el-2", "中文", { selectionType: "after" });
        await win.mouseMove([999, 0], { relative: true });
        await win.click([12, 10], { holdMs: 5000, modifiers: ["shift"] });
        await win.scroll({ x: 30, y: 40, deltaLinesY: -2 });
        await win.drag([0, 5], [999, 888], { relative: true });
        await win.paste("<b>Text</b>", { format: "html" });
        await win.typeText("notes");
        await win.pressKey("a", ["command"]);
        await win.sendKeyEvent("Shift", "down");
        await win.toggleMouse("left", "down");
        const held = await tools.cua({method:"getHeldInputs"});
        await tools.cua({method:"releaseHeldInputs"});
        return {apps: state.apps.length, systemInput: caps.systemInput, width: shot.width, action, held: held.held.length};
        "#,
    ).await;
    assert_eq!(
        result["output"]["result"],
        json!({
            "apps": 2, "systemInput": false, "width": 1280, "action": "press", "held": 2
        })
    );
    assert_eq!(result["held_inputs"], json!([]));
    assert_eq!(result["output_truncated"], false);
    assert_eq!(mock.dispatched_methods().len(), 28);
}
