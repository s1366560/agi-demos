//! Exercise the real Host-mounted journal. Only the guest's code selector is
//! substituted, so the permission checks and storage CAS still run normally.
use super::*;
use agistack_runtime::{
    journal::ScopedJournal, scoped_api::service::GuestServiceGate, DeclaredPermission, HostKernel,
    PluginFactory, PluginManifestV2, PluginRuntimeKind, PrincipalContext, RuntimeResult,
    ScopedHostApi, ScopedIdentityPort, ScopedJournalPort, ZeroPrivilegePlugin,
};
use std::sync::Mutex;

const ID: &str = "test.queue";
const USE: &str = "test.queue:use";

fn manifest() -> PluginManifestV2 {
    let mut m = PluginManifestV2::new(ID, "Queue", "1.0.0", PluginRuntimeKind::WasmModule);
    m.schema_version = "2.1".into();
    m.runtime.parallel = true;
    m.runtime.entry = Some("backend/plugin.wasm".into());
    m.permissions.required = vec![
        "storage:journal:self".into(),
        "event:request:host.service.queue".into(),
    ];
    m.permissions.declares.push(DeclaredPermission {
        id: USE.into(),
        description: String::new(),
        default_roles: vec!["owner".into()],
    });
    m
}

struct Package(&'static str);
#[async_trait]
impl GuestServiceGate for Package {
    fn artifact(&self) -> Option<&str> {
        Some(self.0)
    }
    async fn select(&self, _: PrincipalContext, _: &str) -> RuntimeResult<String> {
        Ok("queue".into())
    }
}
#[async_trait]
impl ZeroPrivilegePlugin for Package {
    fn manifest(&self) -> PluginManifestV2 {
        manifest()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.activate_guest_service(Arc::new(Self(self.0))).await
    }
}
#[derive(Clone, Default)]
struct Adapter(Arc<Mutex<Option<ScopedJournal>>>);
impl PluginFactory for Adapter {
    fn manifest(&self) -> PluginManifestV2 {
        manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(self.clone())
    }
}
#[async_trait]
impl ZeroPrivilegePlugin for Adapter {
    fn manifest(&self) -> PluginManifestV2 {
        manifest()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        *self.0.lock().unwrap() = Some(host.journal(USE)?);
        Ok(())
    }
}
struct Identity;
impl ScopedIdentityPort for Identity {
    fn principal_for(&self, _: &str, _: &str) -> Option<PrincipalContext> {
        Some(PrincipalContext::local_desktop())
    }
}

async fn mount(
    storage: Arc<dyn ScopedJournalPort>,
    profile: &str,
    code: &'static str,
) -> (HostKernel, ScopedJournal) {
    let kernel = HostKernel::new(profile);
    kernel.attach_journal_port(storage);
    kernel.attach_identity_port(Arc::new(Identity));
    let adapter = Adapter::default();
    let provider = adapter.clone();
    kernel
        .register_guest_adapter(manifest(), move || Arc::new(provider))
        .unwrap();
    kernel
        .mount_plugin(Arc::new(Package(code)), None, None)
        .await
        .unwrap();
    let journal = adapter.0.lock().unwrap().take().unwrap();
    (kernel, journal)
}
fn worker(journal: &ScopedJournal, code: &'static str) -> Runtime {
    Runtime::new(Store::new(journal.clone()), Model::new(code))
        .with_publication(&Publication::default(), code)
}

#[tokio::test]
async fn local_restart_recovers_committed_package_after_missing_publication() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("journal.db");
    let storage = || {
        Arc::new(
            agistack_storage_sqlite::SqliteStore::open(&file)
                .unwrap()
                .journal(),
        )
    };
    let (old, a) = mount(storage(), "desktop", "v1").await;
    worker(&a, "v1").publish().await.unwrap();
    let client = Runtime::new(
        Store::new(ScopedJournal::owned(ID, storage())),
        Model::new("reader"),
    );
    let c = Caller {
        owner: Owner {
            tenant: "default".into(),
            user: "local-owner".into(),
        },
        auth: Value::Null,
    };
    let channel = room(&client, &c).await;
    let receipt = client.send(&c, message("pending", &channel)).await.unwrap();
    // The old process ended before the committed package could publish.
    old.unload_plugin(ID, false).await.unwrap();
    let (current, b) = mount(storage(), "desktop", "v2").await;
    assert!(worker(&b, "not-the-loaded-code").publish().await.is_err());
    let recovered = worker(&b, "v2");
    recovered.publish().await.unwrap();
    assert!(recovered.published());
    assert!(worker(&a, "v1").publish().await.is_err());
    let task = tokio::spawn(async move { recovered.serve().await });
    done(&client, &c, &receipt.task_id, "v2").await;
    task.abort();
    let _ = task.await;
    // A separate HTTP profile can join matching code but cannot use its
    // own local package pointer to undo this profile's publication.
    let (other, stale) = mount(storage(), "cloud", "v1").await;
    assert!(worker(&stale, "v1").publish().await.is_err());
    other.unload_plugin(ID, false).await.unwrap();
    let (_, same) = mount(storage(), "cloud", "v2").await;
    worker(&same, "v2").publish().await.unwrap();
    current.unload_plugin(ID, false).await.unwrap();
}

#[tokio::test]
async fn legacy_digest_is_adopted_once_without_restoring_the_old_fence() {
    let db = agistack_storage_sqlite::SqliteStore::open_in_memory().unwrap();
    let port = Arc::new(db.journal());
    let previous = ScopedJournal::owned(ID, port.clone());
    let live = || Arc::new(|| true) as Arc<dyn Fn() -> bool + Send + Sync>;
    let old = previous.publish_worker("v1", None, live()).await.unwrap();
    let (_, local) = mount(port, "desktop", "v1").await;
    let (left, right) = tokio::join!(
        local.publish_worker("v1", None, live()),
        local.publish_worker("v1", None, live())
    );
    let current = left.unwrap();
    assert_eq!(current.revision(), old.revision() + 1);
    assert_eq!(current.revision(), right.unwrap().revision());
    assert!(previous
        .commit_claim("org", "user", Default::default(), &old, live())
        .await
        .is_err());
}

#[tokio::test]
#[ignore = "requires an isolated BOT_TEST_PG"]
async fn cold_pg_mount_cannot_replace_a_different_fleet_publication() {
    let url = std::env::var("BOT_TEST_PG").unwrap();
    let db = agistack_storage_pg::PgStore::connect(&url, 3)
        .await
        .unwrap();
    db.migrate().await.unwrap();
    let port = Arc::new(db.journal());
    let (one, a) = mount(port.clone(), "cloud", "v1").await;
    worker(&a, "v1").publish().await.unwrap();
    let (_, b) = mount(port, "cloud", "v2").await;
    assert!(worker(&b, "v1").publish().await.is_err());
    let standby = worker(&b, "v2");
    assert!(standby.publish().await.is_err());
    assert!(!standby.published());
    one.unload_plugin(ID, false).await.unwrap();
}
