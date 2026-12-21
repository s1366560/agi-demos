//! Each host registers a separate factory for each transport. Its task index
//! survives a hot replacement. No process-global handle or credential is shared.
use super::*;
use agistack_plugin_sdk::native::{
    ExecutionBinding, PluginFactory, PluginManifestV2, ZeroPrivilegePlugin,
};

struct Factory<T> {
    bridge: T,
    jobs: Arc<Mutex<Jobs>>,
}

pub fn shared_factory<T: Transport + PluginFactory + Clone>(bridge: T) -> impl PluginFactory {
    Factory {
        bridge,
        jobs: Arc::default(),
    }
}

impl<T: Transport + PluginFactory + Clone> PluginFactory for Factory<T> {
    fn manifest(&self) -> PluginManifestV2 {
        self.bridge.manifest()
    }
    fn guest_contract(&self) -> PluginManifestV2 {
        self.bridge.guest_contract()
    }
    fn legacy_guest_contract(&self, _profile: &str, version: &str) -> Option<PluginManifestV2> {
        if !matches!(version, "0.2.1" | "0.2.2") {
            return None;
        }
        let mut old = self.guest_contract();
        old.runtime.parallel = false;
        // The first-party Agent bridge predates its journal. The ACP
        // transport has always required a durable dispatch reservation.
        old.permissions.required.retain(|grant| {
            grant != "event:publish:bot.v2.event.bridge"
                && (self.bridge.strict_journal() || grant != "storage:journal:self")
        });
        old.events
            .publishes
            .retain(|spec| spec.topic != agistack_bot_protocol::TOPIC_BRIDGE_EVENT_V2);
        Some(old)
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(Factory {
            bridge: self.bridge.clone(),
            jobs: self.jobs.clone(),
        })
    }
}

#[async_trait]
impl<T: Transport + PluginFactory + Clone> ZeroPrivilegePlugin for Factory<T> {
    fn manifest(&self) -> PluginManifestV2 {
        self.bridge.manifest()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        mount(self.bridge.clone(), host, self.jobs.clone())
    }
}

pub fn activate(transport: impl Transport, host: &ScopedHostApi) -> RuntimeResult<()> {
    mount(transport, host, Arc::default())
}

pub(super) struct Owner {
    pub runtime: Runtime,
    pub binding: ExecutionBinding,
}

impl Owner {
    pub async fn drive(
        &self,
        p: PrincipalContext,
        req: Request,
        worker: Worker,
        stop: watch::Sender<bool>,
    ) -> Value {
        let bridge = self.runtime.bridge.as_ref();
        let host = &self.runtime.host;
        let authorized = || require_authority(host, &p, bridge).is_ok();
        if !authorized() {
            return receipts::unknown();
        }
        let future = bridge.drive(host.clone(), p.clone(), req, worker);
        tokio::pin!(future);
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                result=&mut future=>return if authorized(){result}else{receipts::unknown()},
                _=tick.tick()=>if !authorized(){
                    stop.send_replace(true);
                    let _=tokio::time::timeout(Duration::from_secs(2),&mut future).await;
                    return receipts::unknown();
                }
            }
        }
    }
}

fn mount(
    transport: impl Transport,
    host: &ScopedHostApi,
    jobs: Arc<Mutex<Jobs>>,
) -> RuntimeResult<()> {
    let topic = transport.topic();
    let permission = transport.permission();
    let dependency = transport.dependency();
    let journaled = transport.journaled();
    let strict_journal = transport.strict_journal();
    let closed = Arc::new(AtomicBool::new(false));
    let runtime = Arc::new(Runtime {
        bridge: Arc::new(transport),
        host: host.clone(),
        jobs: jobs.clone(),
        closed: closed.clone(),
    });
    if journaled
        && (strict_journal
            || host
                .require_capability("default", "storage:journal:self")
                .is_ok())
    {
        host.events_handle_with_journal(topic, permission, move |env, journal| {
            let runtime = runtime.clone();
            async move {
                let journal = if strict_journal {
                    Some(journal?)
                } else {
                    journal.ok()
                };
                runtime.handle(env, journal).await
            }
        })?;
    } else {
        host.events_handle(
            topic,
            Arc::new(move |env| {
                let runtime = runtime.clone();
                Box::pin(async move { runtime.handle(env, None).await })
            }),
        )?;
    }
    let active = jobs.clone();
    host.events_subscribe(
        DEACTIVATED,
        "*",
        Arc::new(move |env| {
            let active = active.clone();
            Box::pin(async move {
                let target = &env.payload["plugin_id"];
                if env.source_plugin == "host"
                    && (target == "agistack.bot" || dependency.is_some_and(|id| target == id))
                {
                    let mut state = active.lock().await;
                    state.window.deactivated = Some(Instant::now());
                    for job in state.entries.values() {
                        job.stop.send_replace(true);
                    }
                }
            })
        }),
    )?;
    let host_for_cleanup = host.clone();
    host.on_dispose_async(move || async move {
        closed.store(true, Ordering::Release);
        // A retired activation and a rejected candidate must never cancel
        // another release's work. ExecutionBinding retains each live owner.
        if host_for_cleanup.has_published_replacement() {
            return;
        }
        let handles = {
            let mut state = jobs.lock().await;
            state.window.deactivated = Some(Instant::now());
            std::mem::take(&mut state.entries)
                .into_values()
                .map(|job| {
                    job.stop.send_replace(true);
                    (job.handle, job.receipts, job.events)
                })
                .collect::<Vec<_>>()
        };
        let until = Instant::now() + Duration::from_secs(5);
        for (mut handle, receipts, events) in handles {
            if tokio::time::timeout_at(until, &mut handle).await.is_err() {
                handle.abort();
                let _ = handle.await;
                if let Some(receipts) = receipts {
                    let _ = receipts
                        .orphan("Bridge unloaded while delegated task was running", true)
                        .await;
                }
                if let Some(events) = events {
                    events
                        .emit_terminal_value(
                            &json!({
                                "status": "unknown",
                                "code": "orphaned",
                                "side_effects_possible": true,
                                "text": "Bridge unloaded while delegated task was running",
                            }),
                            0,
                        )
                        .await;
                }
            }
        }
    });
    Ok(())
}
