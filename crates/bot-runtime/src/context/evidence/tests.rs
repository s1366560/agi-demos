use super::*;

fn job() -> Job {
    Job::new(
        BotDefinition {
            context_tokens: 2048,
            ..Default::default()
        },
        Value::Null,
        "bot:review".into(),
        "Check the file".into(),
    )
}

fn present(job: &mut Job, updates: Value) -> Value {
    let mut ctx = json!({"updates": updates});
    let mut tool = contract(false, false);
    let pages = Pages::collect(&mut ctx, job, &mut tool);
    let meter = metering::Meter::new(&job.config, 1024);
    job.context.presentation = pages.pack(&mut ctx, &meter, 0, job).unwrap();
    job.confirm_lines();
    ctx["updates"].take()
}

#[test]
fn only_unloaded_tools_offer_the_first_page_after_complete_returns() {
    let mut j = job();
    let rows = present(
        &mut j,
        json!([
            {"source":"tool","reference":"older","text":null},
            {"source":"tool","reference":"latest","text":"1: checked"},
            {"source":"tool","reference":"empty","text":""}
        ]),
    );
    for (i, key) in [(1, "latest"), (2, "empty")] {
        assert!(rows[i].get("next_offset").is_none());
        assert!(j.select_evidence(&json!({"evidence_id":key})).is_err());
    }
    assert_eq!(rows[0]["next_offset"], 0);
    assert_eq!(j.context.presentation.pending(), 1);
    j.select_evidence(&json!({"evidence_id":"older","evidence_offset":0}))
        .unwrap();
}

#[test]
fn final_tool_page_cannot_be_reopened_at_zero() {
    let mut j = job();
    let source = "证据".repeat(260);
    let updates = json!([{"source":"tool","reference":"read","text":source}]);
    let first = present(&mut j, updates.clone());
    let next = first[0]["next_offset"].as_u64().unwrap();
    assert!(next > 0);
    assert_eq!(j.context.presentation.pending(), 1);
    j.select_evidence(&json!({"evidence_id":"read","evidence_offset":next}))
        .unwrap();
    let last = present(&mut j, updates);
    assert_eq!(last[0]["offset"], next);
    assert!(last[0].get("next_offset").is_none());
    assert!(j
        .select_evidence(&json!({"evidence_id":"read","evidence_offset":0}))
        .is_err());
    assert_eq!(j.context.presentation.pending(), 0);
}
