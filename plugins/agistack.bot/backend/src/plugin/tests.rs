use super::*;

#[test]
fn legacy_guest_contract_handles_0_2_and_0_3_releases_and_validates() {
    let factory = BotFactory::default();
    let current = PluginFactory::manifest(&factory);
    assert_eq!(current.version, "0.4.0");
    current
        .validate()
        .expect("current manifest must validate cleanly");
    let new_routes = [
        ("POST", "/bootstrap"),
        ("POST", "/sections"),
        ("POST", "/privacy/release"),
        ("POST", "/rooms/stop"),
        ("POST", "/rooms/todos"),
        ("POST", "/rooms/tasks"),
        ("POST", "/rooms/goal"),
        ("GET", "/memories/journal"),
        ("POST", "/memories/undo"),
        ("GET", "/search"),
        ("GET", "/side"),
        ("POST", "/side"),
        ("DELETE", "/side/{id}"),
        ("GET", "/usage"),
        ("POST", "/bots/batch-model"),
    ];
    for (method, path) in new_routes {
        assert!(
            current
                .routes
                .iter()
                .any(|r| r.path == path && r.method == method),
            "current manifest must declare {method} {path}"
        );
        assert!(
            current
                .permissions
                .required
                .iter()
                .any(|g| g == &format!("route:register:{path}")),
            "current manifest must declare route:register:{path}"
        );
    }
    for current_or_unknown in ["0.4.0", "0.2.0", "0.2.5", "0.3.8", "0.3.9", "0.4.1"] {
        assert!(
            factory
                .legacy_guest_contract("cloud", current_or_unknown)
                .is_none(),
            "{current_or_unknown} must not return a legacy guest contract"
        );
    }
    let v0_2_4 = factory
        .legacy_guest_contract("cloud", "0.2.4")
        .expect("0.2.4 legacy guest contract");
    assert_eq!(v0_2_4.version, "0.2.4");
    assert!(!v0_2_4.runtime.parallel);
    v0_2_4
        .validate()
        .expect("0.2.4 legacy guest contract must validate cleanly");
    assert!(v0_2_4.routes.iter().any(|r| r.path == "/stream"));
    assert!(v0_2_4
        .permissions
        .required
        .iter()
        .any(|g| g == "route:register:/stream"));
    assert!(
        v0_2_4
            .permissions
            .required
            .iter()
            .any(|g| g == "event:publish:bot.v2.changed")
            && v0_2_4
                .permissions
                .required
                .iter()
                .any(|g| g == "event:subscribe:bot.v2.event.bridge")
    );
    assert!(
        v0_2_4
            .events
            .publishes
            .iter()
            .any(|spec| spec.topic == TOPIC_BOT_CHANGED_V2)
            && v0_2_4
                .events
                .subscribes
                .iter()
                .any(|spec| spec.topic == TOPIC_BRIDGE_EVENT_V2)
    );
    for path in V0_4_0_ROUTES {
        assert!(!v0_2_4.routes.iter().any(|r| r.path == *path));
        assert!(!v0_2_4
            .permissions
            .required
            .iter()
            .any(|g| g == &format!("route:register:{path}")));
    }

    for version in [
        "0.3.0", "0.3.1", "0.3.2", "0.3.3", "0.3.4", "0.3.5", "0.3.6", "0.3.7",
    ] {
        let old = factory
            .legacy_guest_contract("cloud", version)
            .unwrap_or_else(|| panic!("{version} legacy guest contract"));
        assert_eq!(old.version, version);
        assert!(old.runtime.parallel);
        old.validate()
            .expect("0.3.x legacy guest contract must validate cleanly");
        assert!(
            old.routes.iter().any(|r| r.path == "/stream"),
            "{version} must keep /stream"
        );
        assert!(
            old.permissions
                .required
                .iter()
                .any(|g| g == "route:register:/stream"),
            "{version} must keep route:register:/stream"
        );
        assert!(
            old.permissions
                .required
                .iter()
                .any(|g| g == "event:publish:bot.v2.changed")
                && old
                    .permissions
                    .required
                    .iter()
                    .any(|g| g == "event:subscribe:bot.v2.event.bridge"),
            "{version} must keep V2 event grants"
        );
        assert!(
            old.events
                .publishes
                .iter()
                .any(|spec| spec.topic == TOPIC_BOT_CHANGED_V2)
                && old
                    .events
                    .subscribes
                    .iter()
                    .any(|spec| spec.topic == TOPIC_BRIDGE_EVENT_V2),
            "{version} must keep V2 event specs"
        );
        for path in V0_4_0_ROUTES {
            assert!(
                !old.routes.iter().any(|r| r.path == *path),
                "{version} legacy contract must exclude route {path}"
            );
            assert!(
                !old.permissions
                    .required
                    .iter()
                    .any(|g| g == &format!("route:register:{path}")),
                "{version} legacy contract must exclude grant route:register:{path}"
            );
        }
    }
    for version in ["0.2.1", "0.2.2", "0.2.3"] {
        let old = factory
            .legacy_guest_contract("cloud", version)
            .unwrap_or_else(|| panic!("{version} legacy guest contract"));
        assert_eq!(old.version, version);
        assert!(!old.runtime.parallel);
        old.validate()
            .expect("0.2.x legacy guest contract must validate cleanly");
        assert!(
            !old.events
                .publishes
                .iter()
                .any(|spec| spec.topic == TOPIC_BOT_CHANGED_V2)
                && !old
                    .events
                    .subscribes
                    .iter()
                    .any(|spec| spec.topic == TOPIC_BRIDGE_EVENT_V2),
            "{version} legacy contract must exclude V2 events"
        );
        assert!(
            !old.permissions
                .required
                .iter()
                .any(|g| g == "event:publish:bot.v2.changed"
                    || g == "event:subscribe:bot.v2.event.bridge"),
            "{version} legacy contract must exclude V2 event grants"
        );
        for path in std::iter::once(&"/stream").chain(V0_4_0_ROUTES.iter()) {
            assert!(
                !old.routes.iter().any(|r| r.path == *path),
                "{version} legacy contract must exclude route {path}"
            );
            assert!(
                !old.permissions
                    .required
                    .iter()
                    .any(|g| g == &format!("route:register:{path}")),
                "{version} legacy contract must exclude grant route:register:{path}"
            );
        }
    }
}

#[test]
fn decision_policy_validates_legacy_pre_0_4_and_current_0_4_contracts_strictly() {
    let legacy = agistack_bot_contracts::decisions::legacy_contract(false, false);
    let current = agistack_bot_contracts::decisions::contract(false, false);
    assert_ne!(legacy["parameters"], current["parameters"]);
    let mut malformed = legacy.clone();
    malformed["parameters"]["properties"]["action"]["enum"]
        .as_array_mut()
        .unwrap()
        .push(json!("extra_action"));

    for ver in ["0.2.3", "0.2.4", "0.2.4-local.1", "0.3.5", "0.3.6", "0.3.7"] {
        assert!(
            validate_decision_policy(ver, false, false, "p".into(), legacy.clone()).is_ok(),
            "{ver} must accept legacy decision contract"
        );
        assert!(
            validate_decision_policy(ver, false, false, "p".into(), current.clone()).is_err(),
            "{ver} must reject 0.4.0 decision contract"
        );
        assert!(
            validate_decision_policy(ver, false, false, "p".into(), malformed.clone()).is_err(),
            "{ver} must reject malformed decision contract"
        );
    }
    for ver in ["0.3.8", "0.4.0", "0.4.0-rc.1"] {
        assert!(
            validate_decision_policy(ver, false, false, "p".into(), current.clone()).is_ok(),
            "{ver} must accept current decision contract"
        );
        assert!(
            validate_decision_policy(ver, false, false, "p".into(), legacy.clone()).is_err(),
            "{ver} must reject legacy decision contract"
        );
    }
}
