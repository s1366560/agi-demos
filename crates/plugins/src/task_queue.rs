//! Serialized FIFO plugin mutation task queue (inspired by `dsh-plugin-hub`).
//!
//! Guarantees that at most one install/update/uninstall mutation runs at a time,
//! preventing concurrent filesystem corruption, enforcing monotonic progress
//! (`0..=100`), exposing bounded log tails, and supporting cooperative cancellation.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const MAX_TASK_HISTORY: usize = 100;
const MAX_TASK_LINES: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginTaskKind {
    Install,
    Update,
    Uninstall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginTaskStatus {
    Pending,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginTaskSnapshot {
    pub id: String,
    pub kind: PluginTaskKind,
    pub plugin_id: String,
    pub spec: String,
    pub status: PluginTaskStatus,
    pub progress: u8,
    pub stage: String,
    pub lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub needs_restart: bool,
    pub needs_reload: bool,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
}

/// Outcome returned by a task runner upon successful completion.
#[derive(Debug, Clone, Default)]
pub struct TaskCompletion {
    pub needs_restart: bool,
    pub needs_reload: bool,
    pub summary_line: Option<String>,
}

/// Live progress and cancellation handle passed into each queued task closure.
#[derive(Clone)]
pub struct TaskContext {
    task_id: String,
    cancelled: Arc<AtomicBool>,
    queue: Arc<PluginTaskQueueInner>,
}

impl TaskContext {
    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn check_cancelled(&self) -> Result<(), String> {
        if self.is_cancelled() {
            Err("task cancelled by user".to_string())
        } else {
            Ok(())
        }
    }

    /// Advance monotonic progress (`0..=100`), stage label, and append an optional log line.
    pub fn report(&self, progress: u8, stage: impl Into<String>, line: Option<String>) {
        let stage = stage.into();
        if let Ok(mut guard) = self.queue.state.lock() {
            if let Some(entry) = guard.active_tasks.get_mut(&self.task_id) {
                let capped = progress.min(100);
                if capped > entry.snapshot.progress {
                    entry.snapshot.progress = capped;
                }
                entry.snapshot.stage = stage;
                if let Some(msg) = line {
                    entry.snapshot.lines.push(msg);
                    if entry.snapshot.lines.len() > MAX_TASK_LINES {
                        let drop_n = entry.snapshot.lines.len() - MAX_TASK_LINES;
                        entry.snapshot.lines.drain(..drop_n);
                    }
                }
            }
        }
    }
}

type TaskRunner =
    Box<dyn FnOnce(TaskContext) -> BoxFuture<'static, Result<TaskCompletion, String>> + Send>;

pub(crate) struct PreparedTask {
    snapshot: PluginTaskSnapshot,
    runner: TaskRunner,
}

impl PreparedTask {
    pub(crate) fn new<F, Fut>(
        kind: PluginTaskKind,
        plugin_id: impl Into<String>,
        spec: impl Into<String>,
        runner: F,
    ) -> Self
    where
        F: FnOnce(TaskContext) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<TaskCompletion, String>> + Send + 'static,
    {
        let plugin_id = plugin_id.into();
        let spec = spec.into();
        let id = format!("ptask-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let now_ms = Utc::now().timestamp_millis();

        let snapshot = PluginTaskSnapshot {
            id,
            kind,
            plugin_id: plugin_id.clone(),
            spec,
            status: PluginTaskStatus::Pending,
            progress: 0,
            stage: "queued".to_string(),
            lines: vec![format!("Queued {:?} task for '{}'", kind, plugin_id)],
            error: None,
            needs_restart: false,
            needs_reload: false,
            created_at_ms: now_ms,
            started_at_ms: None,
            finished_at_ms: None,
        };

        Self {
            snapshot,
            runner: Box::new(move |ctx| Box::pin(runner(ctx))),
        }
    }
}

struct TaskEntry {
    seq: u64,
    snapshot: PluginTaskSnapshot,
    cancelled: Arc<AtomicBool>,
}

struct QueuedJob {
    id: String,
    runner: TaskRunner,
}

#[derive(Default)]
struct QueueState {
    /// Active tasks (`Pending` or `Running`). Never truncated.
    active_tasks: HashMap<String, TaskEntry>,
    /// Monotonic sequence number for deterministic newest-first ordering in `list()`.
    next_seq: u64,
    /// Completed/failed/cancelled history, newest at front, capped at `MAX_TASK_HISTORY`.
    completed_history: VecDeque<PluginTaskSnapshot>,
    /// FIFO execution queue of pending job runners.
    pending_jobs: VecDeque<QueuedJob>,
    /// True while a worker task owns draining `pending_jobs`.
    worker_running: bool,
}

impl QueueState {
    fn record_completed(&mut self, snapshot: PluginTaskSnapshot) {
        self.completed_history.push_front(snapshot);
        while self.completed_history.len() > MAX_TASK_HISTORY {
            self.completed_history.pop_back();
        }
    }
}

struct PluginTaskQueueInner {
    state: Mutex<QueueState>,
}

/// Serialized FIFO background task queue for plugin install/update/uninstall operations.
#[derive(Clone)]
pub struct PluginTaskQueue {
    inner: Arc<PluginTaskQueueInner>,
}

impl Default for PluginTaskQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginTaskQueue {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(PluginTaskQueueInner {
                state: Mutex::new(QueueState::default()),
            }),
        }
    }

    /// Enqueue a serialized mutation task. Rejects duplicate active tasks for the same `plugin_id`.
    pub fn enqueue<F, Fut>(
        &self,
        kind: PluginTaskKind,
        plugin_id: impl Into<String>,
        spec: impl Into<String>,
        runner: F,
    ) -> Result<PluginTaskSnapshot, String>
    where
        F: FnOnce(TaskContext) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<TaskCompletion, String>> + Send + 'static,
    {
        self.enqueue_prepared(PreparedTask::new(kind, plugin_id, spec, runner))
    }

    pub(crate) fn enqueue_prepared(
        &self,
        task: PreparedTask,
    ) -> Result<PluginTaskSnapshot, String> {
        self.enqueue_batch(vec![task])?
            .pop()
            .ok_or_else(|| "missing queued task".into())
    }

    /// Check every target and insert the entire selection under the same lock, so
    /// a concurrent operation cannot leave a rejected batch partially queued.
    pub(crate) fn enqueue_batch(
        &self,
        batch: Vec<PreparedTask>,
    ) -> Result<Vec<PluginTaskSnapshot>, String> {
        let mut snapshots = Vec::with_capacity(batch.len());
        if batch.is_empty() {
            return Ok(snapshots);
        }
        let should_spawn = {
            let mut guard = self
                .inner
                .state
                .lock()
                .map_err(|_| "task queue lock poisoned".to_string())?;
            {
                let mut active: BTreeSet<&str> = guard
                    .active_tasks
                    .values()
                    .map(|t| t.snapshot.plugin_id.as_str())
                    .collect();
                for task in &batch {
                    let plugin_id = &task.snapshot.plugin_id;
                    if !active.insert(plugin_id.as_str()) {
                        return Err(format!(
                            "a plugin operation is already in progress for '{plugin_id}'"
                        ));
                    }
                }
            }
            for PreparedTask { snapshot, runner } in batch {
                guard.next_seq = guard.next_seq.saturating_add(1);
                let seq = guard.next_seq;
                guard.pending_jobs.push_back(QueuedJob {
                    id: snapshot.id.clone(),
                    runner,
                });
                guard.active_tasks.insert(
                    snapshot.id.clone(),
                    TaskEntry {
                        seq,
                        snapshot: snapshot.clone(),
                        cancelled: Arc::new(AtomicBool::new(false)),
                    },
                );
                snapshots.push(snapshot);
            }
            if !guard.worker_running {
                guard.worker_running = true;
                true
            } else {
                false
            }
        };

        if should_spawn {
            let worker_guard = WorkerRunningGuard {
                inner: Arc::clone(&self.inner),
                in_flight_task_id: None,
                polled: false,
                exited_cleanly: false,
            };
            tokio::spawn(async move {
                run_worker_loop(worker_guard).await;
            });
        }

        Ok(snapshots)
    }

    pub fn list(&self) -> Vec<PluginTaskSnapshot> {
        self.inner
            .state
            .lock()
            .map(|g| {
                let mut active: Vec<&TaskEntry> = g.active_tasks.values().collect();
                active.sort_by_key(|a| std::cmp::Reverse(a.seq));
                let mut out = Vec::with_capacity(active.len() + g.completed_history.len());
                out.extend(active.into_iter().map(|t| t.snapshot.clone()));
                out.extend(g.completed_history.iter().cloned());
                out
            })
            .unwrap_or_default()
    }

    pub fn get(&self, task_id: &str) -> Option<PluginTaskSnapshot> {
        self.inner.state.lock().ok().and_then(|g| {
            g.active_tasks
                .get(task_id)
                .map(|t| t.snapshot.clone())
                .or_else(|| {
                    g.completed_history
                        .iter()
                        .find(|t| t.id == task_id)
                        .cloned()
                })
        })
    }

    /// Cancel a pending or running task cooperatively.
    pub fn cancel(&self, task_id: &str) -> Result<PluginTaskSnapshot, String> {
        let mut guard = self
            .inner
            .state
            .lock()
            .map_err(|_| "task queue lock poisoned".to_string())?;
        if let Some(status) = guard.active_tasks.get(task_id).map(|e| e.snapshot.status) {
            return match status {
                PluginTaskStatus::Pending => {
                    let mut entry = guard
                        .active_tasks
                        .remove(task_id)
                        .expect("active task verified present");
                    entry.cancelled.store(true, Ordering::Release);
                    entry.snapshot.status = PluginTaskStatus::Cancelled;
                    entry.snapshot.stage = "cancelled".to_string();
                    entry.snapshot.finished_at_ms = Some(Utc::now().timestamp_millis());
                    entry
                        .snapshot
                        .lines
                        .push("Cancelled before execution".to_string());
                    let snap = entry.snapshot.clone();
                    guard.pending_jobs.retain(|job| job.id != task_id);
                    guard.record_completed(entry.snapshot);
                    Ok(snap)
                }
                PluginTaskStatus::Running => {
                    let entry = guard
                        .active_tasks
                        .get_mut(task_id)
                        .expect("active task verified present");
                    entry.cancelled.store(true, Ordering::Release);
                    entry.snapshot.lines.push(
                        "Cancellation requested; rolling back at next checkpoint".to_string(),
                    );
                    Ok(entry.snapshot.clone())
                }
                _ => Ok(guard.active_tasks[task_id].snapshot.clone()),
            };
        }
        if let Some(snap) = guard
            .completed_history
            .iter()
            .find(|t| t.id == task_id)
            .cloned()
        {
            return Ok(snap);
        }
        Err(format!("unknown plugin task '{task_id}'"))
    }

    /// Await completion of a specific task (convenience helper for tests & synchronous agent tools).
    pub async fn wait_for(&self, task_id: &str, timeout_ms: u64) -> Option<PluginTaskSnapshot> {
        let deadline =
            tokio::time::Instant::now() + std::time::Duration::from_millis(timeout_ms.max(50));
        loop {
            let snap = self.get(task_id)?;
            if matches!(
                snap.status,
                PluginTaskStatus::Done | PluginTaskStatus::Failed | PluginTaskStatus::Cancelled
            ) {
                return Some(snap);
            }
            if tokio::time::Instant::now() >= deadline {
                return self.get(task_id);
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
    }
}

/// Hand off the HTTP worker while synchronously verifying a package. Keep
/// borrowed guards in this task and never park a blocking thread across an
/// async wait (including nested I/O or a guest compiler job).
pub(crate) fn package_step<T>(step: impl FnOnce() -> T) -> T {
    if tokio::runtime::Handle::try_current()
        .is_ok_and(|rt| rt.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
    {
        tokio::task::block_in_place(step)
    } else {
        step()
    }
}

/// RAII guard guaranteeing `worker_running` is never wedged if a task runner
/// panics or the worker future is cancelled/dropped mid-execution or before
/// its first poll (e.g. during Tokio runtime shutdown).
struct WorkerRunningGuard {
    inner: Arc<PluginTaskQueueInner>,
    in_flight_task_id: Option<String>,
    polled: bool,
    exited_cleanly: bool,
}

impl Drop for WorkerRunningGuard {
    fn drop(&mut self) {
        if self.exited_cleanly {
            return;
        }
        let respawn_handle = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if !self.polled {
                // Dropped before first poll (e.g., runtime shutting down): do NOT respawn
                // to avoid recursive drop->spawn->drop cycles, and release `worker_running`.
                guard.worker_running = false;
                None
            } else {
                if let Some(task_id) = self.in_flight_task_id.take() {
                    if let Some(mut entry) = guard.active_tasks.remove(&task_id) {
                        entry.snapshot.finished_at_ms = Some(Utc::now().timestamp_millis());
                        entry.snapshot.status = PluginTaskStatus::Failed;
                        entry.snapshot.stage = "failed".to_string();
                        entry.snapshot.error = Some("task runner panicked or aborted".to_string());
                        entry
                            .snapshot
                            .lines
                            .push("Error: task runner panicked or aborted".to_string());
                        guard.record_completed(entry.snapshot);
                    }
                }
                if !guard.pending_jobs.is_empty() {
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        guard.worker_running = true;
                        Some(handle)
                    } else {
                        guard.worker_running = false;
                        None
                    }
                } else {
                    guard.worker_running = false;
                    None
                }
            }
        };
        if let Some(handle) = respawn_handle {
            let next_guard = WorkerRunningGuard {
                inner: Arc::clone(&self.inner),
                in_flight_task_id: None,
                polled: false,
                exited_cleanly: false,
            };
            handle.spawn(async move {
                run_worker_loop(next_guard).await;
            });
        }
    }
}

async fn run_worker_loop(mut worker_guard: WorkerRunningGuard) {
    worker_guard.polled = true;
    let inner = Arc::clone(&worker_guard.inner);

    loop {
        let next_job = {
            let mut guard = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut found = None;
            while let Some(job) = guard.pending_jobs.pop_front() {
                if let Some(entry) = guard.active_tasks.get_mut(&job.id) {
                    entry.snapshot.status = PluginTaskStatus::Running;
                    entry.snapshot.started_at_ms = Some(Utc::now().timestamp_millis());
                    entry.snapshot.stage = "running".to_string();
                    let cancelled = Arc::clone(&entry.cancelled);
                    worker_guard.in_flight_task_id = Some(job.id.clone());
                    found = Some((job, cancelled));
                    break;
                }
            }
            if found.is_none() {
                guard.worker_running = false;
                worker_guard.exited_cleanly = true;
            }
            found
        };

        let Some((job, cancelled)) = next_job else {
            return;
        };

        let ctx = TaskContext {
            task_id: job.id.clone(),
            cancelled: Arc::clone(&cancelled),
            queue: Arc::clone(&inner),
        };
        let mut run = (job.runner)(ctx);
        let outcome = std::future::poll_fn(|cx| package_step(|| run.as_mut().poll(cx))).await;
        let finished_ms = Utc::now().timestamp_millis();

        let mut guard = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        worker_guard.in_flight_task_id = None;
        if let Some(mut entry) = guard.active_tasks.remove(&job.id) {
            entry.snapshot.finished_at_ms = Some(finished_ms);
            match outcome {
                Ok(done) => {
                    if cancelled.load(Ordering::Acquire) {
                        entry.snapshot.status = PluginTaskStatus::Cancelled;
                        entry.snapshot.stage = "cancelled".to_string();
                    } else {
                        entry.snapshot.status = PluginTaskStatus::Done;
                        entry.snapshot.progress = 100;
                        entry.snapshot.stage = "done".to_string();
                        entry.snapshot.needs_restart = done.needs_restart;
                        entry.snapshot.needs_reload = done.needs_reload;
                        if let Some(line) = done.summary_line {
                            entry.snapshot.lines.push(line);
                        }
                    }
                }
                Err(err) => {
                    if cancelled.load(Ordering::Acquire) {
                        entry.snapshot.status = PluginTaskStatus::Cancelled;
                        entry.snapshot.stage = "cancelled".to_string();
                        entry.snapshot.error = Some(err.clone());
                        entry.snapshot.lines.push(format!("Cancelled: {err}"));
                    } else {
                        entry.snapshot.status = PluginTaskStatus::Failed;
                        entry.snapshot.stage = "failed".to_string();
                        entry.snapshot.error = Some(err.clone());
                        entry.snapshot.lines.push(format!("Error: {err}"));
                    }
                }
            }
            guard.record_completed(entry.snapshot);
        }
    }
}

#[cfg(test)]
#[path = "task_queue_tests.rs"]
mod tests;

#[cfg(test)]
mod batch_scheduling_tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn synchronous_install_step_keeps_progress_and_cancellation_schedulable() {
        let queue = PluginTaskQueue::new();
        let (started, verifying) = tokio::sync::oneshot::channel();
        let (release, resume) = std::sync::mpsc::channel();
        let first = PreparedTask::new(
            PluginTaskKind::Update,
            "first",
            "v2",
            move |ctx| async move {
                tokio::task::yield_now().await;
                ctx.report(60, "verifying", None);
                started.send(()).unwrap();
                // Model synchronous verification. Bound the wait so a starved
                // request fails the test instead of hanging the test runtime.
                resume
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .map_err(|_| "worker did not service the cancellation request")?;
                ctx.check_cancelled()?;
                Ok(TaskCompletion::default())
            },
        );
        let second = PreparedTask::new(PluginTaskKind::Update, "second", "v2", |_| async {
            Ok(TaskCompletion::default())
        });
        let jobs = queue.enqueue_batch(vec![first, second]).unwrap();

        // Like an HTTP handler, this must run on the runtime worker, not
        // the test's block_on thread.
        let client = queue.clone();
        tokio::spawn(async move {
            verifying.await.unwrap();
            let tasks = client.list();
            let active = tasks.iter().find(|task| task.plugin_id == "first").unwrap();
            let next = tasks
                .iter()
                .find(|task| task.plugin_id == "second")
                .unwrap();
            assert_eq!(active.status, PluginTaskStatus::Running);
            assert_eq!(active.progress, 60);
            assert_eq!(next.status, PluginTaskStatus::Pending);
            client.cancel(&active.id).unwrap();
            release.send(()).unwrap();
        })
        .await
        .unwrap();

        let done = queue.wait_for(&jobs[1].id, 2_000).await.unwrap();
        assert_eq!(done.status, PluginTaskStatus::Done);
        let cancelled = queue.get(&jobs[0].id).unwrap();
        assert_eq!(cancelled.status, PluginTaskStatus::Cancelled);
        assert_eq!(cancelled.error.as_deref(), Some("task cancelled by user"));
    }

    #[tokio::test]
    async fn batch_conflicts_reject_every_task_before_the_worker_can_start() {
        let q = PluginTaskQueue::new();
        let job = |id| {
            PreparedTask::new(PluginTaskKind::Update, id, "release", |_| async {
                Ok(TaskCompletion::default())
            })
        };
        let existing = q.enqueue_prepared(job("busy")).unwrap();
        assert!(q.enqueue_batch(vec![job("first"), job("busy")]).is_err());
        assert!(q.enqueue_batch(vec![job("first"), job("first")]).is_err());
        assert_eq!(q.list(), vec![existing]);
        let accepted = q.enqueue_batch(vec![job("first"), job("second")]).unwrap();
        assert_eq!(
            q.wait_for(&accepted[1].id, 2_000).await.unwrap().status,
            PluginTaskStatus::Done
        );
        assert_eq!(
            q.get(&accepted[0].id).unwrap().status,
            PluginTaskStatus::Done
        );
    }
}
