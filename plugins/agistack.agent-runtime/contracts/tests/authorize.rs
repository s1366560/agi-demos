use agistack_agent_runtime_contracts::{
    normalize_tenant_id, validate_session_id, AuthorizeSession, TOPIC_AGENT_CMD_AUTHORIZE,
};
use serde_json::json;

#[test]
fn existing_session_requests_are_non_creating_and_do_not_supply_ownership() {
    assert_eq!(TOPIC_AGENT_CMD_AUTHORIZE, "agent.command.authorize");
    assert_eq!(
        AuthorizeSession::existing("demo").payload(),
        json!({
            "session_id":"demo", "create_if_missing":false
        })
    );
    assert_eq!(normalize_tenant_id("  "), "default");
    assert_eq!(normalize_tenant_id(" tenant-a "), "tenant-a");
    for bad in ["", "a/b", "a..b", "white space", "TeNant:a"] {
        assert!(validate_session_id(bad).is_err());
    }
}
