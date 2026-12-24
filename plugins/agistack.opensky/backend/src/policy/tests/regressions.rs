//! Regression tests covering security, bounds, strict protocol parser,
//! structural risk floors, workflow amplification, wasm32 clamping, and
//! shortcut handling.

use std::collections::BTreeMap;

use serde_json::json;

use super::action;
use crate::policy::*;

#[test]
fn risk_proposal_escapes_zero_width_bidi_and_control_characters_while_failing_closed() {
    let injected_cases = [
        ("Del\u{200B}ete account", "[U+200B]"),
        ("P\u{00AD}ay now", "[U+00AD]"),
        ("Del\u{FEFF}ete all", "[U+FEFF]"),
        ("支\u{200B}付", "[U+200B]"),
        ("De\u{202E}lete\u{202C}", "[U+202E]"),
        ("Delete\tCmd+Backspace", "[U+0009]"),
        ("Pay\u{2028}now", "[U+2028]"),
        ("Pay\u{2029}now", "[U+2029]"),
        ("Delete\rall", "[U+000D]"),
        ("Delete\x0ball", "[U+000B]"),
        ("Delete\x0call", "[U+000C]"),
        ("Delete\u{0085}all", "[U+0085]"),
    ];
    for (label, expected_escape) in injected_cases {
        let mut click = action("click", "none");
        click.x = Some(100.0);
        click.y = Some(100.0);
        let verdict = classify_risk(
            &click,
            &RiskContext {
                control_name: Some(label.into()),
                ..Default::default()
            },
        );
        assert_eq!(
            verdict.cost,
            RiskCost::Unknown,
            "mutating click without audited agent verdict must fail closed for '{label}'"
        );
        assert!(verdict.needs_hand);
        assert!(
            verdict.sanitized_proposal.contains(expected_escape),
            "sanitized proposal must expose {expected_escape}: {}",
            verdict.sanitized_proposal
        );
    }

    // Even innocuous-sounding labels must never silently default to RiskCost::None
    // without an audited agent verdict.
    for safe in ["Order history", "Move up", "Move down", "Orders"] {
        let mut click = action("click", "none");
        click.x = Some(150.0);
        click.y = Some(150.0);
        let verdict = classify_risk(
            &click,
            &RiskContext {
                control_name: Some(safe.into()),
                ..Default::default()
            },
        );
        assert_eq!(
            verdict.cost,
            RiskCost::Unknown,
            "mutating click '{safe}' must fail closed without an audited agent verdict"
        );
        assert!(verdict.needs_hand);
    }
}

#[test]
fn scroll_validator_handles_i32_min_without_overflow_panic() {
    let mut scroll_dy = action("scroll", "none");
    scroll_dy.dy = Some(i32::MIN);
    assert!(matches!(
        validate_desktop_batch(&[scroll_dy]),
        Err(PolicyError::InvalidArgument { index: 0, .. })
    ));

    let mut scroll_dx = action("scroll", "none");
    scroll_dx.dx = Some(i32::MIN);
    assert!(matches!(
        validate_desktop_batch(&[scroll_dx]),
        Err(PolicyError::InvalidArgument { index: 0, .. })
    ));
}

#[test]
fn declared_unknown_effect_and_unnamed_clicks_align_cost_and_needs_hand() {
    let wait_unknown = action("wait", "unknown");
    let wait_verdict = classify_risk(&wait_unknown, &RiskContext::default());
    assert_eq!(wait_verdict.cost, RiskCost::Unknown);
    assert!(wait_verdict.needs_hand);

    let mut unnamed_click = action("click", "none");
    unnamed_click.x = Some(400.0);
    unnamed_click.y = Some(400.0);
    let floor = structural_risk_floor(&unnamed_click, &RiskContext::default());
    assert_eq!(floor.floor_cost, RiskCost::Unknown);
    assert!(floor.floor_needs_hand);
    let click_verdict = classify_risk(&unnamed_click, &RiskContext::default());
    assert_eq!(click_verdict.cost, RiskCost::Unknown);
    assert!(click_verdict.needs_hand);
}

#[test]
fn protocol_command_parser_rejects_malformed_learn_browser_and_screenshot_region_inputs() {
    assert_eq!(
        parse_protocol_command("/learn start"),
        Some(LocalCommand::Learning(LearningCommand::Invalid))
    );
    assert_eq!(
        parse_protocol_command("/learn start Invalid_Slug"),
        Some(LocalCommand::Learning(LearningCommand::Invalid))
    );
    assert_eq!(
        parse_protocol_command("/learn extra"),
        Some(LocalCommand::Learning(LearningCommand::Invalid))
    );

    assert_eq!(
        parse_protocol_command("/browser"),
        Some(LocalCommand::Browser(BrowserCommand::Invalid))
    );
    assert_eq!(
        parse_protocol_command("/browser close extra"),
        Some(LocalCommand::Browser(BrowserCommand::Invalid))
    );

    assert_eq!(
        parse_protocol_command("/screenshot 10 foo 20 bar 30 40 delete all"),
        None
    );
    assert_eq!(
        parse_protocol_command("/screenshot 10 20 300 400"),
        Some(LocalCommand::CopyRegion {
            x: 10.0,
            y: 20.0,
            w: 300.0,
            h: 400.0,
        })
    );
}

#[test]
fn workflow_binder_rejects_repeated_placeholder_length_amplification() {
    let step = compile_workflow_step("type {{chunk}}{{chunk}}{{chunk}}", true)
        .expect("compile multi-placeholder type");
    let mut vars = BTreeMap::new();
    vars.insert("chunk".into(), "a".repeat(2_000));
    assert!(matches!(
        bind_workflow_placeholders(&[step], &vars),
        Err(PolicyError::InvalidWorkflowStep { .. })
    ));
}

#[test]
fn dispatch_layout_badges_clamps_u64_max_count_without_wasm32_truncation() {
    let controls: Vec<ControlRect> = (0..60)
        .map(|i| ControlRect {
            control_ref: format!("c0123456789ab-{}", i + 1),
            label: format!("Item {}", i + 1),
            role: "button".into(),
            x: 40.0 + ((i % 10) as f64) * 110.0,
            y: 40.0 + ((i / 10) as f64) * 70.0,
            width: 80.0,
            height: 28.0,
        })
        .collect();

    // 1u64 << 32 would truncate to 0 on 32-bit wasm32 without pre-narrowing clamp.
    for huge in [1u64 << 32, u64::MAX] {
        let result = dispatch(
            "opensky.layout_badges",
            json!({ "controls": controls, "max_count": huge }),
        )
        .expect("layout_badges returns array");
        let badges: Vec<NumberedBadge> = serde_json::from_value(result).expect("deserialize");
        assert_eq!(badges.len(), MAX_NUMBERED_BADGES);
    }
}

#[test]
fn risky_alt_modified_close_quit_and_bare_modifier_key_down_floors_are_accurate() {
    for chord in ["Cmd+Option+W", "Cmd+Option+Shift+Q", "Ctrl+Alt+W"] {
        let mut press = action("press", "none");
        press.text = Some(chord.into());
        let floor = structural_risk_floor(&press, &RiskContext::default());
        assert_eq!(
            floor.floor_cost,
            RiskCost::Delete,
            "shortcut '{chord}' must establish Delete floor"
        );
        assert!(floor.floor_needs_hand);
    }

    for modifier in ["shift", "ctrl", "alt", "meta", "cmd"] {
        let mut kd = action("key_down", "none");
        kd.text = Some(modifier.into());
        let floor = structural_risk_floor(&kd, &RiskContext::default());
        assert_eq!(
            floor.floor_cost,
            RiskCost::None,
            "key_down('{modifier}') must not have an Unknown structural floor"
        );
        assert!(!floor.floor_needs_hand);
        assert!(floor.requires_agent_review);
    }
}

#[test]
fn workflow_scroll_handles_i32_min_keyboard_rejects_coords_and_label_handles_double_spaces() {
    assert!(matches!(
        compile_workflow_step("scroll -2147483648", true),
        Err(PolicyError::InvalidWorkflowStep { .. })
    ));

    for (kind, text) in [
        ("type", "secret"),
        ("press", "primary+c"),
        ("key_down", "shift"),
        ("key_up", "shift"),
    ] {
        let mut step = action(kind, "none");
        step.text = Some(text.into());
        step.x = Some(500.0);
        step.y = Some(500.0);
        assert!(
            matches!(
                validate_desktop_batch(&[step]),
                Err(PolicyError::InvalidArgument { index: 0, .. })
            ),
            "keyboard action '{kind}' with x/y coordinates must be rejected"
        );
    }

    assert_eq!(
        parse_protocol_command("/label 100   200   Submit Now"),
        Some(LocalCommand::Label {
            text: "Submit Now".into(),
            x: 100.0,
            y: 200.0,
        })
    );
}
