//! One permit covers discovery, durable reservation and execution. Control and
//! receipt lookups never consume permits. A dropped task frees its slot even if
//! it never reached the worker (timeout, cancellation or provider unload).
use super::*;
use std::sync::Weak;

const GLOBAL: usize = 512;
const TENANT: usize = 256;
const USER: usize = 128;
const REPLIES: usize = 512;
// A start RPC has a 12 s timeout and a 16 s worker lease. Cancellation can
// arrive before the workspace snapshot, or during discovery/reservation.
const START_WINDOW: Duration = Duration::from_secs(16);

#[derive(Default)]
pub(super) struct LaunchWindow {
    stopped: BTreeMap<String, Instant>,
    pub(super) deactivated: Option<Instant>,
}

impl LaunchWindow {
    pub(super) fn cancel(&mut self, key: String, now: Instant) {
        self.stopped.retain(|_, until| *until > now);
        self.stopped.insert(key, now + START_WINDOW);
    }

    pub(super) fn allows(&self, key: &str, began: Instant, now: Instant) -> bool {
        now < began + START_WINDOW
            && self.deactivated.is_none_or(|t| began > t)
            && self.stopped.get(key).is_none_or(|until| *until <= now)
    }
}

pub(super) struct Permit {
    tenant: String,
    user: String,
}

#[derive(Default)]
pub(super) struct Admission(Vec<Weak<Permit>>);

impl Admission {
    pub(super) fn acquire(&mut self, tenant: &str, user: &str) -> RuntimeResult<Arc<Permit>> {
        let (mut account, mut owner) = (0, 0);
        self.0.retain(|weak| {
            let Some(slot) = weak.upgrade() else {
                return false;
            };
            if slot.tenant == tenant {
                account += 1;
                owner += usize::from(slot.user == user);
            }
            true
        });
        if self.0.len() >= GLOBAL || account >= TENANT || owner >= USER {
            return Err(error("adapter busy"));
        }
        let permit = Arc::new(Permit {
            tenant: tenant.into(),
            user: user.into(),
        });
        self.0.push(Arc::downgrade(&permit));
        Ok(permit)
    }
}

impl Jobs {
    pub(super) fn lookup(&mut self, key: &str) -> Option<&mut Job> {
        if self
            .entries
            .get(key)
            .and_then(|j| j.expires.get())
            .is_some_and(|at| *at <= Instant::now())
        {
            self.entries.remove(key);
        }
        self.entries.get_mut(key)
    }

    pub(super) fn prune(&mut self, now: Instant) {
        self.window.stopped.retain(|_, until| *until > now);
        let mut finished = Vec::new();
        self.entries.retain(|key, job| match job.expires.get() {
            Some(&expiry) if expiry > now => {
                finished.push((expiry, key.clone()));
                true
            }
            Some(_) => false,
            None => !job.handle.is_finished(),
        });
        if finished.len() > REPLIES {
            finished.sort_unstable();
            for (_, key) in finished.drain(..finished.len() - REPLIES) {
                self.entries.remove(&key);
            }
        }
    }
}

#[test]
fn preflight_may_not_outlive_a_cancellation_or_provider_unload() {
    let t = Instant::now();
    let mut window = LaunchWindow::default();
    assert!(window.allows("a", t, t));
    let later = t + Duration::from_millis(10);
    window.cancel("a".into(), later);
    assert!(!window.allows("a", t, later));
    assert!(!window.allows("a", t, later + START_WINDOW));
    assert!(window.allows("b", t, later));
    window.deactivated = Some(later);
    assert!(!window.allows("b", t, later));
    assert!(window.allows("b", later + START_WINDOW, later + START_WINDOW));
}

#[test]
fn admission_is_scoped_and_releases_on_drop() {
    let mut admission = Admission::default();
    let mut permits = Vec::new();
    for tenant in ["a", "b"] {
        for user in ["one", "two"] {
            for _ in 0..USER {
                permits.push(admission.acquire(tenant, user).unwrap());
            }
            assert!(admission.acquire(tenant, user).is_err());
        }
        assert!(admission.acquire(tenant, "three").is_err());
    }
    assert!(admission.acquire("c", "one").is_err());
    permits.pop();
    let _replacement = admission.acquire("c", "one").unwrap();
    assert!(admission.acquire("b", "two").is_err());
    drop(permits);
    assert!(admission.acquire("b", "two").is_ok());
}

#[tokio::test]
async fn fast_completions_do_not_exhaust_admission() {
    let mut jobs = Jobs::default();
    for index in 0..513 {
        let mut handle = tokio::spawn(async {});
        (&mut handle).await.unwrap();
        let expires = Arc::new(OnceLock::new());
        expires
            .set(Instant::now() + Duration::from_secs(300))
            .unwrap();
        jobs.entries.insert(
            index.to_string(),
            Job {
                owner: Weak::new(),
                decisions: BTreeMap::new(),
                digest: String::new(),
                run_id: None,
                progress: watch::channel(update("completed", "done")).0,
                controls: mpsc::channel(1).0,
                stop: watch::channel(false).0,
                handle,
                expires,
                receipts: None,
                events: None,
            },
        );
    }
    jobs.prune(Instant::now());
    let _permit = jobs.admission.acquire("new", "user").unwrap();
    assert_eq!(jobs.entries.len(), 512);
}

#[tokio::test]
async fn cache_keeps_running_jobs_and_reclaims_finished_replies() {
    let mut jobs = Jobs::default();
    let (stop, mut rx) = watch::channel(false);
    let (progress, _) = watch::channel(update("running", ""));
    let (controls, _) = mpsc::channel(1);
    let expires = Arc::new(OnceLock::new());
    let finished = expires.clone();
    let handle = tokio::spawn(async move {
        rx.changed().await.unwrap();
        finished
            .set(Instant::now() + Duration::from_secs(300))
            .unwrap();
    });
    jobs.entries.insert(
        "job".into(),
        Job {
            owner: Weak::new(),
            decisions: BTreeMap::new(),
            digest: String::new(),
            run_id: Some("original".into()),
            progress,
            controls,
            stop,
            handle,
            expires,
            receipts: None,
            events: None,
        },
    );
    jobs.prune(Instant::now() + Duration::from_secs(3600));
    let job = jobs.entries.get_mut("job").unwrap();
    let stale: Request =
        serde_json::from_value(json!({"action":"cancel","run_id":"stale"})).unwrap();
    assert!(job.respond(stale, "").is_err());
    assert!(!*job.stop.borrow());
    job.stop.send_replace(true);
    (&mut job.handle).await.unwrap();
    let expiry = *job.expires.get().unwrap();
    jobs.prune(expiry - Duration::from_secs(1));
    assert!(jobs.entries.contains_key("job"));
    jobs.prune(expiry);
    assert!(jobs.entries.is_empty());
}

#[tokio::test]
async fn repeated_decisions_observe_progress_but_never_enqueue_or_reverse_an_approval() {
    let (controls, mut queue) = mpsc::channel(4);
    let (progress, _) = watch::channel(approval("gate", "request", false));
    let mut job = Job {
        run_id: None,
        owner: Weak::new(),
        decisions: BTreeMap::new(),
        digest: String::new(),
        progress,
        controls,
        stop: watch::channel(false).0,
        handle: tokio::spawn(std::future::pending()),
        expires: Arc::new(OnceLock::new()),
        receipts: None,
        events: None,
    };
    let vote = |id: &str, approved| {
        serde_json::from_value(json!({
            "action":"approve","approval_id":id,"approved":approved,
        }))
        .unwrap()
    };
    assert_eq!(
        job.respond(vote("gate", true), "").unwrap()["status"],
        "running"
    );
    assert_eq!(
        job.respond(vote("gate", true), "").unwrap()["status"],
        "running"
    );
    assert!(job.respond(vote("gate", false), "").is_err());
    assert!(queue.try_recv().is_ok());
    assert!(queue.try_recv().is_err());
    job.progress.send_replace(update("completed", "result"));
    assert_eq!(
        job.respond(vote("gate", true), "").unwrap()["status"],
        "completed"
    );
    assert!(job.respond(vote("different", true), "").is_err());
    assert!(job.respond(vote("gate", false), "").is_err());
    job.handle.abort();
    let _ = (&mut job.handle).await;
    job.progress.send_replace(update("running", ""));
    assert_eq!(
        job.respond(vote("gate", true), "").unwrap()["status"],
        "unknown"
    );
    assert!(job.respond(vote("gate", false), "").is_err());
}
