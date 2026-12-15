use serde_json::{from_value, json};

#[test]
fn legacy_defaults_stay_wire_compatible() {
    let execd: agistack_mcp_contracts::ConnectExecdRequest = from_value(json!({})).unwrap();
    assert_eq!(execd.name, "execd");
    assert_eq!(execd.mode, "local");
    assert_eq!(execd.workspace_root, ".");
    let server: agistack_mcp_contracts::AddMcpServerRequest =
        from_value(json!({"name":"stdio"})).unwrap();
    assert_eq!(server.transport, "stdio");
}
