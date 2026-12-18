use super::*;

struct WriteProbe(AtomicUsize);

#[async_trait]
impl ToolHost for WriteProbe {
    fn list_tools(&self) -> Vec<String> {
        vec!["change".into()]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        (name == "change").then(|| ToolDefinition::new(name, "change", json!({})))
    }

    async fn call(&self, _: &str, input: &str) -> CoreResult<String> {
        self.0.fetch_add(1, Ordering::Relaxed);
        let request = serde_json::from_str::<Value>(input).unwrap();
        if request["defer"] == true {
            tokio::task::yield_now().await;
        }
        match request["mode"].as_str() {
            Some("unknown") => Err(CoreError::Tool("lost acknowledgement".into())),
            Some("rejected") => Err(CoreError::ToolRejected("invalid argument".into())),
            Some("pending") => futures::future::pending().await,
            _ => Ok("done".into()),
        }
    }
}

async fn check_caught_nested_write(via_bus: bool) {
    use agistack_core::agent::session::ToolCallSpec;
    let pipeline = Arc::new(ToolExecutionPipeline::default());
    let probe = Arc::new(WriteProbe(AtomicUsize::new(0)));
    let kernel = agistack_runtime::HostKernel::new("test");
    let bus = kernel.events().clone();
    let mut registration = None;
    let host = CompositeToolHost::new("s", SessionLog::new("s"), pipeline.clone())
        .with_provider(probe.clone());
    let host = if via_bus {
        let callbacks = bus.clone();
        registration = Some(
            mount_ptc(
                &kernel,
                Arc::new(move |env| {
                    let callbacks = callbacks.clone();
                    Box::pin(async move {
                        // The provider catches both errors and returns no audit records.
                        for mode in [env.payload["arguments"]["input"].clone(), json!("ok")] {
                            let _ = callbacks
                                .request(EventEnvelope::new(
                                    env.payload["callback_topic"].as_str().unwrap(),
                                    PTC,
                                    &env.to_principal(),
                                    json!({"tool":"change","arguments":{"mode":mode}}),
                                ))
                                .await;
                        }
                        Ok(json!({"output":"caught"}))
                    })
                }),
            )
            .await,
        );
        host.with_provider(Arc::new(RunCodeAdvertiser))
            .with_event_bus(bus.clone(), PrincipalContext::local_desktop())
    } else {
        host.with_ptc(Arc::new(agistack_ptc_wasm::WasmtimePtcRuntime::new()))
    };
    let step = host.build_tool_step(&[]).unwrap();
    let source = r#"
        try { await tools.change({mode: input}); } catch (_) {}
        try { await tools.change({mode: "ok"}); } catch (_) {}
        return "caught";
    "#;
    for (index, mode) in ["rejected", "unknown", "rejected"].into_iter().enumerate() {
        probe.0.store(0, Ordering::Relaxed);
        let call = ToolCallSpec {
            call_id: format!("outer-{index}"),
            name: RUN_CODE_TOOL.into(),
            raw_arguments: json!({"source":source, "input":mode}).to_string(),
        };
        let result = pipeline
            .execute_call("s", &call, &step, &host, None, None)
            .await;
        if mode == "unknown" {
            assert!(
                result
                    .error
                    .as_ref()
                    .is_some_and(|err| err.outcome_unknown()),
                "{result:?}"
            );
            assert_eq!(probe.0.load(Ordering::Relaxed), 1);
        } else {
            assert!(!result.is_error, "{result:?}");
            assert_eq!(probe.0.load(Ordering::Relaxed), 2);
        }
        assert!(!bus
            .handled_topics()
            .iter()
            .any(|(topic, _)| topic.starts_with("ptc.callback.")));
    }
    if let Some(fiber) = registration {
        fiber.dispose().await;
    }
}

#[tokio::test]
async fn direct_run_code_preserves_caught_nested_unknown() {
    check_caught_nested_write(false).await;
}

#[tokio::test]
async fn callback_run_code_preserves_caught_nested_unknown() {
    check_caught_nested_write(true).await;
}

#[tokio::test]
async fn concurrent_nested_writes_wait_for_the_previous_receipt_while_reads_continue() {
    let pipeline = Arc::new(ToolExecutionPipeline::default());
    let probe = Arc::new(WriteProbe(AtomicUsize::new(0)));
    let host = CompositeToolHost::new("s", SessionLog::new("s"), pipeline.clone())
        .with_provider(probe.clone())
        .with_provider(Arc::new(PingHost));
    let step = host.build_tool_step(&["ping"]).unwrap();
    for mode in ["ok", "rejected", "unknown"] {
        probe.0.store(0, Ordering::Relaxed);
        let effects = PtcEffects::default();
        let dispatch = ToolPtcDispatch::new(
            "s",
            &pipeline,
            &step,
            &host,
            None,
            &["change".into(), "ping".into()],
            3,
        )
        .with_effects(&effects);
        let mut first = dispatch.invoke_tool("a", "change", json!({"mode":mode,"defer":true}));
        let mut next = dispatch.invoke_tool("b", "change", json!({}));
        let mut read = dispatch.invoke_tool("c", "ping", json!({}));
        assert!(futures::poll!(&mut first).is_pending());
        assert!(futures::poll!(&mut next).is_pending());
        assert!(matches!(
            futures::poll!(&mut read),
            std::task::Poll::Ready(Ok(_))
        ));
        assert_eq!(probe.0.load(Ordering::Relaxed), 1);
        assert_eq!(first.await.is_ok(), mode == "ok");
        assert_eq!(next.await.is_err(), mode == "unknown");
        assert_eq!(
            probe.0.load(Ordering::Relaxed),
            if mode == "unknown" { 1 } else { 2 }
        );
        assert_eq!(effects.finish().is_err(), mode == "unknown");
    }
}

#[tokio::test]
async fn unfinished_nested_writes_cannot_be_reported_as_success() {
    let pipeline = Arc::new(ToolExecutionPipeline::default());
    let probe = Arc::new(WriteProbe(AtomicUsize::new(0)));
    let host = CompositeToolHost::new("s", SessionLog::new("s"), pipeline.clone())
        .with_provider(probe.clone());
    let step = host.build_tool_step(&[]).unwrap();
    let effects = PtcEffects::default();
    let dispatch = ToolPtcDispatch::new("s", &pipeline, &step, &host, None, &["change".into()], 3)
        .with_effects(&effects);
    let mut pending = dispatch.invoke_tool("a", "change", json!({"mode":"pending"}));
    assert!(futures::poll!(&mut pending).is_pending());
    assert!(effects.finish().is_err());
    drop(pending);
    assert!(effects.finish().is_err());
    assert!(dispatch
        .invoke_tool("b", "change", json!({}))
        .await
        .is_err());
    assert_eq!(probe.0.load(Ordering::Relaxed), 1);
}
