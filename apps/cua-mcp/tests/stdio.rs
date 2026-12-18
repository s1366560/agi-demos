//! End-to-end NDJSON + QuickJS tests. Explicitly disable helper discovery.
use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Stdio};

fn call_batch(calls: &[(&str, Value)]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_agistack-cua-mcp"))
        .env_remove("AGISTACK_CUA_HELPER_BIN")
        .env_remove("AGISTACK_CUA_INPUT_MODE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let mut stdin = child.stdin.take().unwrap();
        for (id, (name, args)) in calls.iter().enumerate() {
            let params = json!({"name":name, "arguments":args});
            let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":params});
            writeln!(stdin, "{req}").unwrap();
        }
    }

    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let results: Vec<_> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .enumerate()
        .map(|(id, line)| {
            let item: Value = serde_json::from_str(line).unwrap();
            assert_eq!(item["id"], id);
            item["result"].clone()
        })
        .collect();
    assert_eq!(results.len(), calls.len());
    results
}

fn expect_error(result: &Value, message: &str) {
    assert_eq!(result["isError"], true, "{result}");
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(message),
        "{result}"
    );
}

#[test]
fn validates_mcp_arguments_before_executing() {
    let results = call_batch(&[
        ("cua_run_code", json!({"code":"return 1","timeout_ms":99})),
        (
            "cua_run_code",
            json!({"code":"return 1","timeout_ms":120001}),
        ),
        (
            "cua_run_code",
            json!({"code":"return 1","timeout_ms":"1000"}),
        ),
        ("cua_run_code", json!({"code":"return 1","timeout":10})),
        ("cua_run_code", json!({"code":"\n"})),
        ("cua_reset", json!({"session_id":"other"})),
        ("cua_get_api_reference", json!([])),
    ]);
    for result in results {
        expect_error(&result, "INVALID_PARAMS");
    }
}

#[test]
fn object_api_denies_forbidden_apps_without_helper_and_survives_errors() {
    let results = call_batch(&[
        (
            "cua_run_code",
            json!({"code":"return await cua.getApp('Keychain Access')"}),
        ),
        (
            "cua_run_code",
            json!({"code":"return await cua.listApps()"}),
        ),
        ("cua_run_code", json!({"code":"while(true){}"})),
        (
            "cua_run_code",
            json!({"code":"inspect('测试', 1 + 2); return 42;","timeout_ms":120000}),
        ),
        ("cua_run_code", json!({"code":"return 'a'.repeat(66000);"})),
    ]);
    expect_error(&results[0], "APP_TARGET_FORBIDDEN");
    expect_error(&results[1], "NATIVE_HELPER_ERROR");
    expect_error(&results[2], "PTC_FUEL_EXHAUSTED");
    let parse = |n: usize| -> Value {
        assert_eq!(results[n]["isError"], false);
        serde_json::from_str(results[n]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(
        parse(3)["output"],
        json!({"inspected":["测试",3],"result":42})
    );
    assert_eq!(parse(4)["output_truncated"], true);
}

#[test]
fn only_directly_inspected_inline_images_become_mcp_image_blocks() {
    let image = json!({
        "mimeType":"image/png","width":1,"height":1,
        "dataUrl":"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
    });
    let code = format!(
        r#"
        const img = {image};
        inspect("test", img, {{...img, mimeType:"image/jpeg"}}, {{...img,dataUrl:"file:///tmp/nonexistent"}});
        inspect({{...img,dataUrl:"data:image/png;base64,INVALID="}});
    "#
    );
    let results = call_batch(&[
        ("cua_run_code", json!({"code":code})),
        ("cua_run_code", json!({"code":format!("return {image};")})),
    ]);
    let blocks = results[0]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[1]["mimeType"], "image/png");
    assert_eq!(
        blocks[1]["data"],
        image["dataUrl"]
            .as_str()
            .unwrap()
            .split_once(',')
            .unwrap()
            .1
    );
    let text: Value = serde_json::from_str(blocks[0]["text"].as_str().unwrap()).unwrap();
    let inspected = &text["output"]["inspected"];
    assert_eq!(inspected[0], "test");
    assert_eq!(inspected[1]["contentIndex"], 1);
    assert!(inspected[1].get("dataUrl").is_none());
    assert_eq!(inspected[1]["width"], 1);
    assert_eq!(inspected[2]["dataUrl"], image["dataUrl"]);
    let direct = results[1]["content"].as_array().unwrap();
    assert_eq!(direct.len(), 1);
    let text: Value = serde_json::from_str(direct[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text["output"]["result"], image);
}
