//! Regression tests covering Review Round 1 security, bounds, parser,
//! workflow amplification, wasm32 clamping, and shortcut findings.

use std::collections::BTreeMap;

use serde_json::json;

use super::action;
use crate::policy::*;

#[test]
fn risk_classifier_strips_zero_width_and_bidi_before_keyword_and_banking_matching() {
    let injected_cases = [
        ("Del\u{200B}ete account", RiskCost::Delete, "[U+200B]"),
        ("P\u{00AD}ay now", RiskCost::Pay, "[U+00AD]"),
        ("Del\u{FEFF}ete all", RiskCost::Delete, "[U+FEFF]"),
        ("支\u{200B}付", RiskCost::Pay, "[U+200B]"),
        ("De\u{202E}lete\u{202C}", RiskCost::Delete, "[U+202E]"),
    ];
    for (label, expected_cost, expected_escape) in injected_cases {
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
            verdict.cost, expected_cost,
            "hidden chars must not bypass risk classification for '{label}'"
        );
        assert!(verdict.needs_hand);
        assert!(
            verdict.sanitized_proposal.contains(expected_escape),
            "sanitized proposal must still expose {expected_escape}: {}",
            verdict.sanitized_proposal
        );
    }

    let mut click = action("click", "none");
    click.x = Some(100.0);
    click.y = Some(100.0);
    let bank_verdict = classify_risk(
        &click,
        &RiskContext {
            control_name: Some("Continue".into()),
            browser_url: Some("https://secure.ch\u{200B}ase.com/transfer".into()),
            ..Default::default()
        },
    );
    assert_eq!(bank_verdict.cost, RiskCost::Pay);
    assert!(bank_verdict.needs_hand);
}

#[test]
fn whitespace_separators_preserve_word_boundaries_in_risk_classification() {
    let label_cases = [
        ("Delete\tCmd+Backspace", RiskCost::Delete, "[U+0009]"),
        ("Pay\u{2028}now", RiskCost::Pay, "[U+2028]"),
        ("Pay\u{2029}now", RiskCost::Pay, "[U+2029]"),
        ("Delete\rall", RiskCost::Delete, "[U+000D]"),
        ("Delete\x0ball", RiskCost::Delete, "[U+000B]"),
        ("Delete\x0call", RiskCost::Delete, "[U+000C]"),
        ("Delete\u{0085}all", RiskCost::Delete, "[U+0085]"),
    ];
    for (label, expected_cost, expected_escape) in label_cases {
        let mut click = action("click", "none");
        click.x = Some(120.0);
        click.y = Some(120.0);
        let verdict = classify_risk(
            &click,
            &RiskContext {
                control_name: Some(label.into()),
                ..Default::default()
            },
        );
        assert_eq!(
            verdict.cost, expected_cost,
            "whitespace separator in '{label}' must preserve word boundary"
        );
        assert!(verdict.needs_hand);
        assert!(
            verdict.sanitized_proposal.contains(expected_escape),
            "sanitized proposal must still escape {expected_escape}: {}",
            verdict.sanitized_proposal
        );
    }

    let mut click = action("click", "none");
    click.x = Some(120.0);
    click.y = Some(120.0);
    for title in [
        "Wire\ttransfer - Portal",
        "Wire\r\ntransfer - Portal",
        "Wire\u{2028}transfer",
    ] {
        let verdict = classify_risk(
            &click,
            &RiskContext {
                control_name: Some("Continue".into()),
                foreground_window_title: Some(title.into()),
                ..Default::default()
            },
        );
        assert_eq!(
            verdict.cost,
            RiskCost::Pay,
            "banking title '{title}' must preserve word boundary"
        );
        assert!(verdict.needs_hand);
    }
}

#[test]
fn harmless_prefix_does_not_blind_trailing_destructive_or_pay_keywords() {
    let bypass_cases = [
        ("Order history - Delete all", RiskCost::Delete),
        ("Move down and delete", RiskCost::Delete),
        ("Move up to Pay $500", RiskCost::Pay),
        ("Order by date and buy now", RiskCost::Pay),
    ];
    for (label, expected_cost) in bypass_cases {
        let mut click = action("click", "none");
        click.x = Some(150.0);
        click.y = Some(150.0);
        let verdict = classify_risk(
            &click,
            &RiskContext {
                control_name: Some(label.into()),
                ..Default::default()
            },
        );
        assert_eq!(
            verdict.cost, expected_cost,
            "trailing keyword in '{label}' must still classify as {expected_cost:?}"
        );
        assert!(verdict.needs_hand);
    }

    // Pure harmless labels remain RiskCost::None.
    for safe in [
        "Order history",
        "Move up",
        "Move down",
        "Order by date",
        "Orders",
    ] {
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
            RiskCost::None,
            "safe label '{safe}' must remain RiskCost::None"
        );
        assert!(!verdict.needs_hand);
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
    let click_verdict = classify_risk(&unnamed_click, &RiskContext::default());
    assert_eq!(click_verdict.cost, RiskCost::Unknown);
    assert!(click_verdict.needs_hand);
}

#[test]
fn local_command_parser_rejects_ambiguous_learning_browser_and_copy_region_inputs() {
    // Finding 5: "learn workflows" must not parse as Learn { name: "s" }.
    assert_eq!(
        parse_local_command("learn workflows", "en", false),
        Some(LocalCommand::Learning(LearningCommand::Invalid))
    );
    assert_eq!(
        parse_local_command("learn workflow", "en", false),
        Some(LocalCommand::Learning(LearningCommand::Invalid))
    );

    // Finding 6: bare "browser" and "close browser extra" must return BrowserCommand::Invalid.
    assert_eq!(
        parse_local_command("browser", "en", false),
        Some(LocalCommand::Browser(BrowserCommand::Invalid))
    );
    assert_eq!(
        parse_local_command("close browser extra", "en", false),
        Some(LocalCommand::Browser(BrowserCommand::Invalid))
    );

    // Finding 7: non-numeric tokens inside copy region must be rejected strictly.
    assert_eq!(
        parse_local_command("copy region 10 foo 20 bar 30 40 delete all", "en", false),
        None
    );
    assert_eq!(
        parse_local_command("copy region 10 20 300 400", "en", false),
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
fn risky_alt_modified_close_quit_and_bare_modifier_key_down_classify_accurately() {
    for chord in ["Cmd+Option+W", "Cmd+Option+Shift+Q", "Ctrl+Alt+W"] {
        let mut press = action("press", "none");
        press.text = Some(chord.into());
        let verdict = classify_risk(&press, &RiskContext::default());
        assert_eq!(
            verdict.cost,
            RiskCost::Delete,
            "shortcut '{chord}' must classify as Delete"
        );
        assert!(verdict.needs_hand);
    }

    for modifier in ["shift", "ctrl", "alt", "meta", "cmd"] {
        let mut kd = action("key_down", "none");
        kd.text = Some(modifier.into());
        let verdict = classify_risk(&kd, &RiskContext::default());
        assert_eq!(
            verdict.cost,
            RiskCost::None,
            "key_down('{modifier}') must not be flagged as Unknown"
        );
        assert!(!verdict.needs_hand);
    }
}
