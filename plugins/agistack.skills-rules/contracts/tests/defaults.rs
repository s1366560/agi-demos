use serde_json::{from_value, json};

#[test]
fn legacy_defaults_stay_wire_compatible() {
    let skill: agistack_skills_rules_contracts::ToggleSkillRequest = from_value(json!({})).unwrap();
    assert!(skill.enabled);
}
