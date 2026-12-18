//! Time the publication boundary separately from guest compilation and IO.
//! Every sample checks the response at both sides of a concurrent upgrade.
use std::{sync::Arc, time::Instant};

use agistack_runtime::{
    EventEnvelope, HostKernel, PluginManifestV2, PluginRuntimeKind, PrincipalContext,
    RuntimeResult, ScopePath, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::json;

const ID: &str = "bench.parallel";
const TOPIC: &str = "bench.release";
const SAMPLES: usize = 1000;

struct Revision(u64);

#[async_trait]
impl ZeroPrivilegePlugin for Revision {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            ID,
            "Release",
            format!("1.0.{}", self.0),
            PluginRuntimeKind::NativeModule,
        );
        m.schema_version = "2.1".into();
        m.runtime.parallel = true;
        m.permissions.required.push(format!("event:handle:{TOPIC}"));
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let revision = self.0;
        host.events_handle(
            TOPIC,
            Arc::new(move |_| Box::pin(async move { Ok(json!(revision)) })),
        )?;
        Ok(())
    }
}

fn p95_us(mut samples: Vec<u128>) -> f64 {
    samples.sort_unstable();
    samples[samples.len() * 95 / 100 - 1] as f64 / 1000.
}

#[tokio::test]
#[ignore = "release-mode measurements run via make bench"]
async fn publish_while_old_requests_are_in_flight() {
    let kernel = HostKernel::new("desktop");
    kernel
        .mount_plugin(Arc::new(Revision(0)), None, None)
        .await
        .unwrap();
    let caller = PrincipalContext::local_desktop();
    let bind = || {
        kernel
            .events()
            .bind_execution(&ScopePath::Global, &caller)
            .unwrap()
    };
    let request = || {
        kernel
            .events()
            .request(EventEnvelope::new(TOPIC, "bench", &caller, json!({})))
    };
    for active in [1, 64] {
        let mut publish = Vec::new();
        let mut draining = Vec::new();
        let mut current = Vec::new();
        for _ in 0..SAMPLES {
            let old: Vec<_> = (0..active).map(|_| bind()).collect();
            let change = kernel.defer_lifecycle([ID].into_iter()).unwrap();
            change.preserve_executions(ID).unwrap();
            let prior = request().await.unwrap().as_u64().unwrap();
            let next = prior + 1;
            change
                .view()
                .run(async {
                    kernel.unload_plugin(ID, false).await.unwrap();
                    kernel
                        .mount_plugin(Arc::new(Revision(next)), None, None)
                        .await
                        .unwrap();
                })
                .await;
            let start = Instant::now();
            let notify = change.commit();
            publish.push(start.elapsed().as_nanos());
            notify.await;
            let start = Instant::now();
            let result = bind().run(request()).await.unwrap();
            current.push(start.elapsed().as_nanos());
            assert_eq!(result, next);
            let start = Instant::now();
            let result = old[active - 1].run(request()).await.unwrap();
            draining.push(start.elapsed().as_nanos());
            assert_eq!(result, prior);
            drop(old);
            assert!(!kernel.has_retired_executions(ID));
        }
        println!("parallel n={SAMPLES} active={active} P95 us publish={:.2} draining={:.2} current={:.2}",
            p95_us(publish),p95_us(draining),p95_us(current));
    }
    kernel.dispose().await;
}

struct ModelRevision(u64);
const MODEL_ID: &str = "bench.model";

#[async_trait]
impl ZeroPrivilegePlugin for ModelRevision {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            MODEL_ID,
            "Model binding",
            format!("1.0.{}", self.0),
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required.push("llm:bind".into());
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.model_bind("bench", self.0.to_string(), false, None, Arc::new(self.0))
    }
}

#[tokio::test]
#[ignore = "release-mode measurements run via make bench"]
async fn model_admission_and_lookup_while_previous_streams_drain() {
    let kernel = HostKernel::new("desktop");
    let mount = |version| kernel.mount_plugin(Arc::new(ModelRevision(version)), None, None);
    mount(0).await.unwrap();
    let principal = PrincipalContext::local_desktop();
    let admit = || {
        kernel
            .events()
            .bind_execution(kernel.scope(), &principal)
            .unwrap()
    };
    let resolve = || async { kernel.execution_model_handle::<u64>().unwrap() };
    let mut admission = Vec::new();
    let mut lookup = Vec::new();
    for revision in 1..=SAMPLES as u64 {
        let old: Vec<_> = (0..64).map(|_| admit()).collect();
        let change = kernel.defer_lifecycle([MODEL_ID].into_iter()).unwrap();
        change.preserve_executions(MODEL_ID).unwrap();
        change
            .view()
            .run(async {
                kernel.unload_plugin(MODEL_ID, false).await.unwrap();
                mount(revision).await.unwrap();
            })
            .await;
        change.commit().await;
        let start = Instant::now();
        let (meta, next) = admit().run(resolve()).await;
        admission.push(start.elapsed().as_nanos());
        assert_eq!((meta.model, *next), (revision.to_string(), revision));
        let start = Instant::now();
        let (meta, prior) = old[0].run(resolve()).await;
        lookup.push(start.elapsed().as_nanos());
        assert_eq!(
            (meta.model, *prior),
            ((revision - 1).to_string(), revision - 1)
        );
        drop(old);
        assert!(!kernel.has_retired_executions(MODEL_ID));
    }
    println!(
        "model n={SAMPLES} active=64 P95 us admission+lookup={:.2} prior_lookup={:.2}",
        p95_us(admission),
        p95_us(lookup)
    );
    kernel.dispose().await;
}

#[tokio::test]
#[ignore = "release-mode measurements run via make bench"]
async fn execution_scoped_callbacks_do_not_share_a_namespace() {
    let host = HostKernel::new("desktop");
    let caller = PrincipalContext::local_desktop();
    let bus = host.events();
    let topic = "bench.callback.read";
    let mut active = Vec::new();
    let mut calls = Vec::with_capacity(SAMPLES);
    let mut setup = Vec::with_capacity(SAMPLES);
    for index in 0..64 {
        let task = bus.bind_execution(&ScopePath::Global, &caller).unwrap();
        active.push((task, index));
    }
    let request = || bus.request_to(ID, EventEnvelope::new(topic, "bench", &caller, json!({})));
    // Reuse the exact same callback address across every active turn.
    for _ in 0..SAMPLES {
        let start = Instant::now();
        let guards = active
            .iter()
            .map(|(task, index)| {
                let value = *index;
                task.register_callback(
                    ID,
                    topic,
                    Arc::new(move |_| Box::pin(async move { Ok(json!(value)) })),
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        setup.push(start.elapsed().as_nanos());
        let start = Instant::now();
        let (task, index) = &active[calls.len() % active.len()];
        let result = task.run(request()).await.unwrap();
        calls.push(start.elapsed().as_nanos());
        assert_eq!(result, json!(index));
        drop(guards);
        assert!(task.run(request()).await.is_err());
    }
    println!(
        "callback n={SAMPLES} active=64 P95 us register_batch={:.2} dispatch={:.2}",
        p95_us(setup),
        p95_us(calls)
    );
    host.dispose().await;
}
