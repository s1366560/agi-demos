//! Pinned unit tests for the pure Wasm32 Opensky policy engine, manifest
//! compliance, locale parity, and guest dispatch.

use std::collections::{BTreeMap, BTreeSet};

use agistack_opensky_contracts::DesktopActionDto;
use agistack_plugin_sdk::PluginManifestV2;
use serde_json::{json, Value};

use super::*;

mod regressions;

pub(super) fn action(kind: &str, effect: &str) -> DesktopActionDto {
    DesktopActionDto {
        action: kind.to_string(),
        effect: effect.to_string(),
        x: None,
        y: None,
        to_x: None,
        to_y: None,
        w: None,
        h: None,
        dx: None,
        dy: None,
        text: None,
        control_ref: None,
        duration_ms: None,
    }
}

#[test]
fn batch_validator_enforces_effect_coordinate_bounds_and_closed_action_set() {
    assert!(matches!(
        validate_desktop_batch(&[]),
        Err(PolicyError::InvalidBatchSize { count: 0, max: 16 })
    ));
    let oversized: Vec<DesktopActionDto> = (0..17).map(|_| action("wait", "none")).collect();
    assert!(matches!(
        validate_desktop_batch(&oversized),
        Err(PolicyError::InvalidBatchSize { count: 17, max: 16 })
    ));

    let mut missing_effect = action("click", "   ");
    missing_effect.x = Some(100.0);
    missing_effect.y = Some(200.0);
    assert!(matches!(
        validate_desktop_batch(&[missing_effect]),
        Err(PolicyError::MissingEffect { index: 0 })
    ));

    for forbidden in ["bash", "shell", "exec", "sh", "cmd", "powershell", "eval"] {
        let mut bad = action(forbidden, "run");
        bad.text = Some("rm -rf /".into());
        assert!(
            matches!(
                validate_desktop_batch(&[bad]),
                Err(PolicyError::UnsupportedAction { index: 0, .. })
            ),
            "expected forbidden action '{forbidden}' to be rejected"
        );
    }

    for bad_coord in [-0.1, 1000.1, f64::NAN, f64::INFINITY] {
        let mut bad = action("click", "none");
        bad.x = Some(bad_coord);
        bad.y = Some(500.0);
        assert!(matches!(
            validate_desktop_batch(&[bad]),
            Err(PolicyError::CoordinateOutOfBounds { index: 0, .. })
        ));
    }

    let mut click = action("click", "none");
    click.x = Some(0.0);
    click.y = Some(1000.0);
    let mut double_click = action("double_click", "none");
    double_click.x = Some(250.0);
    double_click.y = Some(250.0);
    let mut right_click = action("right_click", "none");
    right_click.x = Some(300.0);
    right_click.y = Some(300.0);
    let mut middle_click = action("middle_click", "none");
    middle_click.x = Some(320.0);
    middle_click.y = Some(320.0);
    let mut mv = action("move", "none");
    mv.x = Some(500.0);
    mv.y = Some(500.0);
    let mut drag = action("drag", "move");
    drag.x = Some(100.0);
    drag.y = Some(100.0);
    drag.to_x = Some(900.0);
    drag.to_y = Some(900.0);
    let mut scroll = action("scroll", "none");
    scroll.dy = Some(600);
    let mut typing = action("type", "none");
    typing.text = Some("hello".into());
    let mut press = action("press", "none");
    press.text = Some("Cmd + L".into());
    let mut key_down = action("key_down", "none");
    key_down.text = Some("shift".into());
    let mut key_up = action("key_up", "none");
    key_up.text = Some("shift".into());
    let mut wait = action("wait", "none");
    wait.duration_ms = Some(400);
    let screenshot = action("screenshot", "none");
    let mut label = action("label", "none");
    label.text = Some("Target".into());
    label.x = Some(500.0);
    label.y = Some(400.0);
    let mut zoom = action("zoom", "none");
    zoom.x = Some(100.0);
    zoom.y = Some(100.0);
    zoom.w = Some(400.0);
    zoom.h = Some(400.0);
    let mut click_ctrl = action("click_control", "none");
    click_ctrl.control_ref = Some("c0123456789ab-1".into());

    let valid_batch = vec![
        click,
        double_click,
        right_click,
        middle_click,
        mv,
        drag,
        scroll,
        typing,
        press,
        key_down,
        key_up,
        wait,
        screenshot,
        label,
        zoom,
        click_ctrl,
    ];
    assert_eq!(valid_batch.len(), 16);
    let validated = validate_desktop_batch(&valid_batch).expect("16 valid actions pass");
    assert_eq!(validated.actions.len(), 16);
    assert_eq!(validated.actions[8].text.as_deref(), Some("primary+l"));

    let mut bad_ctrl = action("click_control", "none");
    bad_ctrl.control_ref = Some("c0123456789ab-1".into());
    bad_ctrl.x = Some(10.0);
    bad_ctrl.y = Some(20.0);
    assert!(validate_desktop_batch(&[bad_ctrl]).is_err());
}

#[test]
fn local_command_parser_handles_multilingual_commands_and_15s_scroll_followups() {
    assert_eq!(
        parse_local_command("scroll down", "en", false),
        Some(LocalCommand::Scroll { dy: 600 })
    );
    assert_eq!(
        parse_local_command("向下滚动", "zh-CN", false),
        Some(LocalCommand::Scroll { dy: 600 })
    );
    assert_eq!(
        parse_local_command("向上捲動", "zh-TW", false),
        Some(LocalCommand::Scroll { dy: -600 })
    );
    assert_eq!(
        parse_local_command("아래로 스크롤해줘", "ko", false),
        Some(LocalCommand::Scroll { dy: 600 })
    );
    assert_eq!(
        parse_local_command("打开计算器", "zh-CN", false),
        Some(LocalCommand::Open {
            target: "calculator".into()
        })
    );
    assert_eq!(
        parse_local_command("打開瀏覽器", "zh-TW", false),
        Some(LocalCommand::Open {
            target: "browser".into()
        })
    );
    assert_eq!(
        parse_local_command("계산기 열어줘", "ko", false),
        Some(LocalCommand::Open {
            target: "calculator".into()
        })
    );

    for phrase in ["more", "again", "further", "less"] {
        assert_eq!(
            parse_local_command(phrase, "en", false),
            None,
            "follow-up '{phrase}' must be ignored when inactive"
        );
        assert!(
            matches!(
                parse_local_command(phrase, "en", true),
                Some(LocalCommand::ScrollFollowUp { .. })
            ),
            "follow-up '{phrase}' must match when active"
        );
    }
    assert!(matches!(
        parse_local_command("再滚动一点", "zh-CN", true),
        Some(LocalCommand::ScrollFollowUp {
            kind: ScrollFollowUp::More
        })
    ));
    assert!(matches!(
        parse_local_command("조금 더", "ko", true),
        Some(LocalCommand::ScrollFollowUp {
            kind: ScrollFollowUp::More
        })
    ));

    assert_eq!(
        parse_local_command("show numbers", "en", false),
        Some(LocalCommand::ShowNumbers)
    );
    assert_eq!(
        parse_local_command("click 12", "en", false),
        Some(LocalCommand::ClickNumber { number: 12 })
    );
    assert_eq!(
        parse_local_command("点击编号十二", "zh-CN", false),
        Some(LocalCommand::ClickNumber { number: 12 })
    );
    assert_eq!(
        parse_local_command("hide numbers", "en", false),
        Some(LocalCommand::HideNumbers)
    );
    assert_eq!(
        parse_local_command("record 10 seconds", "en", false),
        Some(LocalCommand::Record { seconds: 10 })
    );
    assert_eq!(parse_local_command("record 16 seconds", "en", false), None);
    assert_eq!(
        parse_local_command("use this window", "en", false),
        Some(LocalCommand::UseThisWindow)
    );
    assert_eq!(
        parse_local_command("check my computer", "en", false),
        Some(LocalCommand::CheckMyComputer)
    );
    assert_eq!(
        parse_local_command("open browser https://example.com/path", "en", false),
        Some(LocalCommand::Browser(BrowserCommand::Open {
            url: "https://example.com/path".into()
        }))
    );
    assert_eq!(
        parse_local_command("open browser http://insecure.example.com", "en", false),
        Some(LocalCommand::Browser(BrowserCommand::Invalid))
    );
    assert_eq!(
        parse_local_command("browser in Billing > click Submit", "en", false),
        Some(LocalCommand::Browser(BrowserCommand::Click {
            name: "Submit".into(),
            scope: Some("Billing".into()),
        }))
    );
    assert_eq!(
        parse_local_command("browser type Email=alice@example.com", "en", false),
        Some(LocalCommand::Browser(BrowserCommand::Type {
            name: "Email".into(),
            text: "alice@example.com".into(),
            scope: None,
        }))
    );
    assert_eq!(
        parse_local_command("learn workflow morning-brief", "en", false),
        Some(LocalCommand::Learning(LearningCommand::Learn {
            name: "morning-brief".into()
        }))
    );
    assert_eq!(
        parse_local_command("review workflow", "en", false),
        Some(LocalCommand::Learning(LearningCommand::Review))
    );
    assert_eq!(
        parse_local_command("cancel workflow", "en", false),
        Some(LocalCommand::Learning(LearningCommand::Cancel))
    );
    assert_eq!(
        parse_local_command("停止聆听", "zh-CN", false),
        Some(LocalCommand::Stop)
    );
    assert_eq!(
        parse_local_command("듣기 중지", "ko", false),
        Some(LocalCommand::Stop)
    );
}

#[test]
fn risk_classifier_detects_destructive_multilingual_actions_and_escapes_bidi_chars() {
    let cases = [
        ("Delete account", RiskCost::Delete, true),
        ("Supprimer le fichier", RiskCost::Delete, true),
        ("Dateien löschen", RiskCost::Delete, true),
        ("Удалить всё", RiskCost::Delete, true),
        ("立即支付", RiskCost::Pay, true),
        ("결제하기", RiskCost::Pay, true),
        ("購入を確定", RiskCost::Pay, true),
        ("ادفع الآن", RiskCost::Pay, true),
        ("Envoyer le message", RiskCost::Send, false),
        ("发送消息", RiskCost::Send, false),
    ];
    for (label, expected_cost, expected_hand) in cases {
        let mut click = action("click", "none");
        click.x = Some(100.0);
        click.y = Some(100.0);
        let verdict = classify_risk(
            &click,
            &RiskContext {
                control_name: Some(label.to_string()),
                ..Default::default()
            },
        );
        assert_eq!(
            verdict.cost, expected_cost,
            "control '{label}' should classify as {expected_cost:?}"
        );
        assert_eq!(
            verdict.needs_hand, expected_hand,
            "control '{label}' needs_hand mismatch"
        );
    }

    let mut benign = action("click", "none");
    benign.x = Some(100.0);
    benign.y = Some(100.0);
    let benign_verdict = classify_risk(
        &benign,
        &RiskContext {
            control_name: Some("Bookmarks".into()),
            ..Default::default()
        },
    );
    assert_eq!(benign_verdict.cost, RiskCost::None);
    assert!(!benign_verdict.needs_hand);

    let mut enter = action("press", "none");
    enter.text = Some("enter".into());
    let term_verdict = classify_risk(
        &enter,
        &RiskContext {
            foreground_app_id: Some("com.googlecode.iterm2".into()),
            foreground_app_name: Some("iTerm2".into()),
            ..Default::default()
        },
    );
    assert_eq!(term_verdict.cost, RiskCost::Run);
    assert!(term_verdict.needs_hand);

    let mut pw_click = action("click", "none");
    pw_click.x = Some(200.0);
    pw_click.y = Some(200.0);
    let pw_verdict = classify_risk(
        &pw_click,
        &RiskContext {
            control_name: Some("Reveal".into()),
            foreground_app_id: Some("com.1password.1password".into()),
            foreground_app_name: Some("1Password".into()),
            ..Default::default()
        },
    );
    assert_ne!(pw_verdict.cost, RiskCost::None);
    assert!(pw_verdict.needs_hand);

    let bank_verdict = classify_risk(
        &pw_click,
        &RiskContext {
            control_name: Some("Continue".into()),
            foreground_app_id: Some("com.google.Chrome".into()),
            browser_url: Some("https://secure.chase.com/web/auth/transfer".into()),
            ..Default::default()
        },
    );
    assert_eq!(bank_verdict.cost, RiskCost::Pay);
    assert!(bank_verdict.needs_hand);

    for chord in ["Cmd+W", "Alt+F4", "Cmd+Q", "Ctrl+Shift+Delete"] {
        let mut press = action("press", "none");
        press.text = Some(chord.into());
        let verdict = classify_risk(&press, &RiskContext::default());
        assert_eq!(
            verdict.cost,
            RiskCost::Delete,
            "shortcut '{chord}' must be high risk"
        );
        assert!(verdict.needs_hand);
    }

    let mut spoofed = action("type", "send");
    spoofed.text = Some("pay\u{202E}txt.exe\u{200B}\u{0007}".into());
    let escaped_verdict = classify_risk(
        &spoofed,
        &RiskContext {
            control_name: Some("Send\u{2066}Now\u{2069}".into()),
            ..Default::default()
        },
    );
    assert!(escaped_verdict.sanitized_proposal.contains("[U+202E]"));
    assert!(escaped_verdict.sanitized_proposal.contains("[U+200B]"));
    assert!(escaped_verdict.sanitized_proposal.contains("[U+0007]"));
    assert!(escaped_verdict.sanitized_proposal.contains("[U+2066]"));
    assert!(escaped_verdict.sanitized_proposal.contains("[U+2069]"));
    assert!(!escaped_verdict.sanitized_proposal.contains('\u{202E}'));
    assert!(!escaped_verdict.sanitized_proposal.contains('\u{200B}'));
}

#[test]
fn workflow_binder_substitutes_placeholders_and_rejects_missing_required_vars() {
    let s1 = compile_workflow_step("type {{query}}", true).expect("compile type");
    let s2 = compile_workflow_step("wait", true).expect("compile wait");
    let s3 = compile_workflow_step("wait for checked {{toggle}}", true).expect("compile wait_for");
    let s4 = compile_workflow_step("expect {{status_label}}", true).expect("compile expect");
    let steps = vec![s1, s2, s3, s4];

    let mut partial = BTreeMap::new();
    partial.insert("query".into(), "quarterly report".into());
    partial.insert("toggle".into(), "Include totals".into());
    assert!(matches!(
        bind_workflow_placeholders(&steps, &partial),
        Err(PolicyError::MissingWorkflowVariable { name }) if name == "status_label"
    ));

    let mut full = partial;
    full.insert("query".into(), "{{status_label}}".into());
    full.insert("status_label".into(), "Ready".into());
    let bound = bind_workflow_placeholders(&steps, &full).expect("bind succeeds");
    assert_eq!(bound.len(), 4);
    assert_eq!(bound[0].text.as_deref(), Some("{{status_label}}"));
    assert_eq!(bound[0].placeholder, None);
    assert_eq!(bound[2].condition.as_deref(), Some("checked"));
    assert_eq!(bound[2].text.as_deref(), Some("Include totals"));
    assert_eq!(bound[3].text.as_deref(), Some("Ready"));
}

#[test]
fn badge_layout_caps_at_48_and_prevents_overlap() {
    let mut controls = Vec::new();
    for i in 0..80 {
        let col = (i % 10) as f64;
        let row = (i / 10) as f64;
        controls.push(ControlRect {
            control_ref: format!("c0123456789ab-{}", i + 1),
            label: format!("Button {}", i + 1),
            role: "button".into(),
            x: 40.0 + col * 110.0,
            y: 40.0 + row * 70.0,
            width: 80.0,
            height: 28.0,
        });
    }
    for extra in 0..5 {
        controls.push(ControlRect {
            control_ref: format!("cffffffffffff-{}", extra + 1),
            label: format!("Stacked {extra}"),
            role: "button".into(),
            x: 40.0,
            y: 40.0,
            width: 80.0,
            height: 28.0,
        });
    }

    let badges = layout_numbered_badges(&controls, 100);
    assert!(badges.len() <= MAX_NUMBERED_BADGES);
    assert_eq!(badges.len(), 48);

    for (idx, a) in badges.iter().enumerate() {
        assert_eq!(a.number, (idx + 1) as u32);
        for b in &badges[idx + 1..] {
            let separated = a.x + a.width <= b.x
                || b.x + b.width <= a.x
                || a.y + a.height <= b.y
                || b.y + b.height <= a.y;
            assert!(
                separated,
                "badges #{} ({:?}) and #{} ({:?}) overlap",
                a.number, a, b.number, b
            );
        }
    }
}

#[test]
fn manifest_validates_against_abi_and_json_schema() {
    let manifest = crate::manifest();
    manifest
        .validate()
        .expect("PluginManifestV2::validate must pass");
    assert_eq!(manifest.schema_version, "2.1");
    assert_eq!(manifest.id, "agistack.opensky");
    assert_eq!(manifest.version, "0.1.0");
    assert_eq!(manifest.compatibility.platforms, vec!["desktop"]);
    assert!(manifest.dependencies.iter().all(|dep| dep.optional));

    // Strict plugin check parity: zero wildcard grants and 1:1 route <-> grant match.
    for perm in manifest
        .permissions
        .required
        .iter()
        .chain(&manifest.permissions.optional)
    {
        assert!(
            !perm.contains('*'),
            "strict packaging forbids wildcard grant '{perm}'"
        );
    }
    let route_grants: BTreeSet<String> = manifest
        .permissions
        .required
        .iter()
        .filter(|p| p.starts_with("route:register:"))
        .cloned()
        .collect();
    let declared_routes: BTreeSet<String> = manifest
        .routes
        .iter()
        .map(|r| format!("route:register:{}", r.path))
        .collect();
    assert_eq!(
        route_grants, declared_routes,
        "manifest route grants must match declared [[routes]] 1:1"
    );

    let toml_raw = include_str!("../../../agistack-plugin.toml");
    let parsed: PluginManifestV2 = toml::from_str(toml_raw).expect("parse toml manifest");
    parsed.validate().expect("parsed manifest validates");

    let data: Value = toml::from_str(toml_raw).expect("toml to json value");
    let schema_raw = include_str!("../../../../../schemas/agistack-plugin.schema.json");
    let schema: Value = serde_json::from_str(schema_raw).expect("parse json schema");
    let validator = jsonschema::draft202012::new(&schema).expect("compile draft202012 schema");
    validator
        .validate(&data)
        .expect("agistack-plugin.toml must conform to agistack-plugin.schema.json");
}

#[test]
fn locale_bundles_are_complete_and_consistent() {
    fn collect_keys(val: &Value, prefix: &str, out: &mut BTreeSet<String>) {
        let map = val.as_object().expect("locale object");
        for (k, v) in map {
            let path = format!("{prefix}.{k}");
            if v.is_object() {
                collect_keys(v, &path, out);
            } else {
                assert!(
                    v.as_str().is_some_and(|s| !s.trim().is_empty()),
                    "empty locale string at {path}"
                );
                assert!(out.insert(path), "duplicate locale key");
            }
        }
    }
    let locales = [
        ("en.json", include_str!("../../../locale/en.json")),
        ("zh-CN.json", include_str!("../../../locale/zh-CN.json")),
        ("zh-TW.json", include_str!("../../../locale/zh-TW.json")),
        ("ko.json", include_str!("../../../locale/ko.json")),
    ];
    let mut baseline = None;
    for (name, raw) in locales {
        let parsed: Value = serde_json::from_str(raw).expect(name);
        for field in ["title", "description"] {
            assert!(
                parsed["meta"][field]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty()),
                "{name} missing meta.{field}"
            );
        }
        let mut keys = BTreeSet::new();
        collect_keys(&parsed["ui"], "ui", &mut keys);
        if let Some(expected) = &baseline {
            assert_eq!(&keys, expected, "{name} ui keys diverge from en.json");
        } else {
            baseline = Some(keys);
        }
    }
}

#[test]
fn guest_policy_dispatch_routes_pure_operations() {
    let parsed = dispatch(
        "opensky.parse_command",
        json!({ "text": "scroll down", "locale": "en", "follow_up_active": false }),
    )
    .expect("parse_command responds");
    assert_eq!(parsed["command"], "scroll");
    assert_eq!(parsed["payload"]["dy"], 600);

    let batch = dispatch(
        "opensky.validate_batch",
        json!([{ "action": "wait", "effect": "none", "duration_ms": 200 }]),
    )
    .expect("validate_batch responds");
    assert_eq!(batch["ok"], true);

    assert!(dispatch("opensky.unknown_op", Value::Null).is_none());
}
