#![cfg(feature = "in-host")]
use agistack_plan_todo::{PlanTodoFactory, PLUGIN_ID};
use agistack_plugin_sdk::native::PluginFactory;

#[test]
fn factory_and_instance_declare_the_same_plan_plugin() {
    let factory = PlanTodoFactory::new(None);
    let manifest = factory.manifest();
    assert_eq!(manifest, factory.build().manifest());
    assert_eq!(manifest.id, PLUGIN_ID);
    assert_eq!(manifest.id, "agistack.plan-todo");
    assert!(manifest
        .routes
        .iter()
        .any(|route| route.path == "/sessions/{id}/plan/approve"));
    assert!(manifest
        .events
        .handles
        .iter()
        .any(|event| event.topic == "tools.invoke.todo_write"));
    manifest.validate().unwrap();
}

#[test]
fn legacy_factory_and_parallel_guest_have_distinct_authority() {
    let old = PlanTodoFactory::new(None).guest_contract();
    let guest = agistack_plugin_sdk::plugin_manifest!();
    assert!(old
        .permissions
        .required
        .iter()
        .any(|grant| grant == "event:request:host.service.plan-todo"));
    assert!(!old.runtime.parallel);
    assert!(guest.runtime.parallel);
    assert!(guest
        .permissions
        .required
        .iter()
        .all(|grant| !grant.starts_with("event:request:host.service.")));
    assert!(guest
        .permissions
        .required
        .iter()
        .any(|grant| grant == "event:request:host.session.document"));
}
