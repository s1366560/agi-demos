//! Existing import paths must point to the plugin's exact types during migration.

use agistack_observability_contracts as observability;
use serde_json::json;

#[test]
fn telemetry_and_audit_keep_legacy_paths_and_event_payloads() {
    assert_eq!(
        observability::TOPIC_AGENT_TELEMETRY_SUMMARY,
        "agent.telemetry.summary"
    );
    assert_eq!(observability::TOPIC_AGENT_AUDIT_LIST, "agent.audit.list");

    let summary = json!({
        "total_sessions": 5, "total_turns": 10,
        "prompt_tokens": 100, "completion_tokens": 20, "cached_tokens": 65,
        "cache_write_tokens": 15, "kv_cache_hit_rate": 0.65,
        "audit_events_count": 1, "dynamic_providers": ["mcp"]
    });
    let plugin: observability::TelemetrySummaryDto =
        serde_json::from_value(summary.clone()).unwrap();
    let domain: agistack_contracts::domain_plugins::TelemetrySummaryDto = plugin;
    let legacy: agistack_contracts::TelemetrySummaryDto = domain;
    assert_eq!(serde_json::to_value(legacy).unwrap(), summary);

    let audit = json!({
        "id": "decision", "kind": "review", "session_id": null, "agent_id": "agent",
        "tool_name": "review", "verdict": "ok", "rationale": "verified",
        "latency_ms": 5, "payload": {"count": 2}, "created_at_ms": 1000
    });
    let plugin: observability::AuditEntryDto = serde_json::from_value(audit.clone()).unwrap();
    let domain: agistack_contracts::domain_plugins::AuditEntryDto = plugin;
    let legacy: agistack_contracts::AuditEntryDto = domain;
    assert_eq!(serde_json::to_value(legacy).unwrap(), audit);
}
