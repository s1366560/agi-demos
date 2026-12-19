use super::*;
use futures::FutureExt;

#[test]
fn two_turns_quiesce_independently_and_only_wake_once() {
    let bus = HostEventBus::new();
    let a = bus.enter_execution("agent").unwrap();
    let b = bus.enter_execution("agent").unwrap();
    let update = bus
        .begin_replacement(&["agent".into(), "dep".into()])
        .unwrap();
    assert!(bus.enter_execution("agent").is_err());
    assert!(bus.enter_execution("dep").is_err());
    assert!(bus.enter_execution("other").is_ok());
    let mut paused = Box::pin(a.checkpoint());
    assert!(paused.as_mut().now_or_never().is_none());
    assert!(!update.ready());
    drop(b);
    assert!(update.ready());
    update.finish(true);
    assert!(paused.now_or_never().unwrap().unwrap());
    assert!(!a.checkpoint().now_or_never().unwrap().unwrap());
    let next = bus.begin_replacement(&["agent".into()]).unwrap();
    assert!(!next.ready());
    drop(a);
    assert!(next.ready());
}

#[test]
fn failed_or_dropped_replacement_cannot_authorize_late_work() {
    let bus = HostEventBus::new();
    let turn = bus.enter_execution("agent").unwrap();
    let update = bus.begin_replacement(&["agent".into()]).unwrap();
    let mut paused = Box::pin(turn.checkpoint());
    assert!(paused.as_mut().now_or_never().is_none());
    assert!(update.ready());
    drop(update);
    assert!(paused.now_or_never().unwrap().is_err());
    assert!(turn.checkpoint().now_or_never().unwrap().is_err());
}

#[test]
fn stop_while_paused_does_not_block_next_install() {
    let bus = HostEventBus::new();
    let turn = bus.enter_execution("agent").unwrap();
    let update = bus.begin_replacement(&["agent".into()]).unwrap();
    assert!(turn.checkpoint().now_or_never().is_none());
    drop(turn);
    update.finish(true);
    assert!(bus.begin_replacement(&["agent".into()]).unwrap().ready());
}

#[test]
fn revocation_during_replacement_invalidates_dispatch() {
    let kernel = crate::HostKernel::new("desktop");
    kernel
        .permissions()
        .set_plugin_grants("agent", ["restricted".to_string()]);
    let turn = kernel.events().enter_execution("agent").unwrap();
    let update = kernel
        .events()
        .begin_replacement(&["agent".into()])
        .unwrap();
    assert!(turn.authorized());
    kernel.permissions().revoke_plugin_grants("agent");
    assert!(!turn.authorized());
    update.finish(true);
    assert!(!turn.authorized());
}

#[test]
fn disabling_then_enabling_never_revives_a_paused_turn() {
    let bus = HostEventBus::new();
    let turn = bus.enter_execution("agent").unwrap();
    let other = bus.enter_execution("other").unwrap();
    let update = bus.begin_replacement(&["agent".into()]).unwrap();
    let (tx, rx) = oneshot::channel();
    turn.on_revoke(move || {
        let _ = tx.send(());
    });
    let mut pending = Box::pin(turn.checkpoint());
    assert!(pending.as_mut().now_or_never().is_none());
    bus.revoke_executions("agent");
    assert!(rx.now_or_never().unwrap().is_ok());
    update.finish(true);
    let fresh = bus.enter_execution("agent").unwrap();
    assert!(pending.now_or_never().unwrap().is_err());
    assert!(!turn.authorized());
    assert!(fresh.authorized());
    assert!(other.authorized());
}
