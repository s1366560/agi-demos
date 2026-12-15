//! Read-only derivation and optimistic revision rules for one session's
//! TeamTask events. Task write scopes are descriptive, never authorization.

use std::collections::{BTreeMap, BTreeSet};

use crate::{CoreError, CoreResult};

use super::session::{SessionEventPayload, SessionLog, TeamTaskSnapshot, TeamTaskStatus};

const MAX_TASKS: usize = 256;
const MAX_EDGES: usize = 32;
const MAX_SCOPES: usize = 32;
const MAX_ID_BYTES: usize = 128;
const MAX_SUBJECT_BYTES: usize = 512;
const MAX_DESCRIPTION_BYTES: usize = 16 * 1024;

#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TeamTaskBoard {
    tasks: BTreeMap<String, TeamTaskSnapshot>,
}

fn invalid(reason: &str) -> CoreError {
    CoreError::Plan(format!("team task projection: {reason}"))
}

fn bounded_label(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

impl TeamTaskBoard {
    /// Read only the owned tail of an already authorized journal. A fork's
    /// inherited history is not a new TeamTask board or a delegation grant.
    /// An invalid known task event invalidates this view, not the old journal.
    pub fn from_authorized_session(log: &SessionLog) -> CoreResult<Self> {
        let inherited = log.inherited_event_count();
        let last_marker = log
            .iter_events()
            .rev()
            .find(|event| {
                matches!(
                    event.payload,
                    SessionEventPayload::SessionEndSeed { inherited: true }
                )
            })
            .map(|event| event.seq);
        if last_marker != (inherited > 0).then_some(inherited) {
            return Err(invalid("fork boundary metadata is missing or inconsistent"));
        }
        let mut board = Self::default();
        for event in log.iter_events().filter(|event| event.seq >= inherited) {
            if let SessionEventPayload::TeamTaskUpdated { snapshot } = &event.payload {
                board.apply_snapshot(snapshot.clone())?;
            }
        }
        Ok(board)
    }

    pub fn task(&self, id: &str) -> Option<&TeamTaskSnapshot> {
        self.tasks.get(id)
    }

    /// Yield live tasks in stable ID order. Validated tombstones remain in the
    /// underlying projection so the same ID cannot be silently reassigned.
    pub fn visible(&self) -> impl Iterator<Item = &TeamTaskSnapshot> {
        self.tasks
            .values()
            .filter(|task| task.status != TeamTaskStatus::Deleted)
    }

    pub(crate) fn task_count(&self) -> usize {
        self.tasks.len()
    }

    /// Validate structural, capacity, revision, prerequisite, and DAG acyclicity
    /// invariants on a deserialized `TeamTaskBoard` before accepting a checkpoint.
    pub(crate) fn validate_invariants(&self) -> CoreResult<()> {
        use TeamTaskStatus::{Completed, Deleted, InProgress};
        if self.tasks.len() > MAX_TASKS {
            return Err(invalid("board capacity exceeded"));
        }
        for (key, task) in &self.tasks {
            if key != &task.id {
                return Err(invalid("task key does not match snapshot id"));
            }
            if task.revision == 0 {
                return Err(invalid("task revision must be >= 1"));
            }
            if !bounded_label(&task.id, MAX_ID_BYTES)
                || !bounded_label(&task.subject, MAX_SUBJECT_BYTES)
                || task.description.len() > MAX_DESCRIPTION_BYTES
                || task
                    .owner_id
                    .as_deref()
                    .is_some_and(|id| !bounded_label(id, MAX_ID_BYTES))
                || task
                    .owner_name
                    .as_deref()
                    .is_some_and(|name| !bounded_label(name, MAX_SUBJECT_BYTES))
                || (task.owner_name.is_some() && task.owner_id.is_none())
                || task.blocked_by.len() > MAX_EDGES
                || task.write_scopes.len() > MAX_SCOPES
                || task
                    .write_scopes
                    .iter()
                    .any(|scope| !bounded_label(scope, MAX_SUBJECT_BYTES))
            {
                return Err(invalid("invalid or oversized snapshot"));
            }
            let direct: BTreeSet<&str> = task.blocked_by.iter().map(String::as_str).collect();
            if direct.len() != task.blocked_by.len() {
                return Err(invalid("duplicate prerequisite"));
            }
            for dep in &direct {
                if !bounded_label(dep, MAX_ID_BYTES) {
                    return Err(invalid("invalid prerequisite id"));
                }
                match self.tasks.get(*dep) {
                    None => return Err(invalid("missing prerequisite")),
                    Some(prereq) if task.status != Deleted && prereq.status == Deleted => {
                        return Err(invalid("live task depends on deleted prerequisite"));
                    }
                    Some(_) => {}
                }
            }
            let mut pending: Vec<&str> = direct.into_iter().collect();
            let mut seen = BTreeSet::new();
            while let Some(dep) = pending.pop() {
                if dep == task.id {
                    return Err(invalid("dependency cycle"));
                }
                if seen.insert(dep) {
                    if let Some(prereq) = self.tasks.get(dep) {
                        pending.extend(prereq.blocked_by.iter().map(String::as_str));
                    }
                }
            }
            if matches!(task.status, InProgress | Completed) && !self.prerequisites_complete(task) {
                return Err(invalid("unfinished prerequisites"));
            }
        }
        Ok(())
    }

    pub fn is_ready(&self, id: &str) -> bool {
        self.tasks.get(id).is_some_and(|task| {
            task.status == TeamTaskStatus::Pending && self.prerequisites_complete(task)
        })
    }

    /// Compare-and-set in the reference projection. This is not a durable
    /// reservation: an actual writer must do validation plus journal append
    /// under a host-owned transaction/CAS and separate permission checks.
    pub fn compare_and_set(
        &mut self,
        expected_revision: Option<u64>,
        snapshot: TeamTaskSnapshot,
    ) -> CoreResult<()> {
        if self.task(&snapshot.id).map(|task| task.revision) != expected_revision {
            return Err(invalid("stale expected revision"));
        }
        self.apply_snapshot(snapshot)
    }

    fn prerequisites_complete(&self, task: &TeamTaskSnapshot) -> bool {
        task.blocked_by.iter().all(|id| {
            self.tasks
                .get(id)
                .is_some_and(|dependency| dependency.status == TeamTaskStatus::Completed)
        })
    }

    fn apply_snapshot(&mut self, next: TeamTaskSnapshot) -> CoreResult<()> {
        use TeamTaskStatus::{Completed, Deleted, InProgress, Pending};
        if !bounded_label(&next.id, MAX_ID_BYTES)
            || !bounded_label(&next.subject, MAX_SUBJECT_BYTES)
            || next.description.len() > MAX_DESCRIPTION_BYTES
            || next
                .owner_id
                .as_deref()
                .is_some_and(|id| !bounded_label(id, MAX_ID_BYTES))
            || next
                .owner_name
                .as_deref()
                .is_some_and(|name| !bounded_label(name, MAX_SUBJECT_BYTES))
            || (next.owner_name.is_some() && next.owner_id.is_none())
            || next.blocked_by.len() > MAX_EDGES
            || next.write_scopes.len() > MAX_SCOPES
            || next
                .write_scopes
                .iter()
                .any(|scope| !bounded_label(scope, MAX_SUBJECT_BYTES))
        {
            return Err(invalid("invalid or oversized snapshot"));
        }

        let current = self.task(&next.id);
        let expected = current.map_or(Some(1), |task| task.revision.checked_add(1));
        if expected != Some(next.revision) {
            return Err(invalid("revision is not the next revision"));
        }
        if current.is_none() && (self.tasks.len() >= MAX_TASKS || next.status != Pending) {
            return Err(invalid(
                "new tasks must be pending within the board capacity",
            ));
        }
        if let Some(old) = current {
            let allowed = matches!(
                (old.status, next.status),
                (Pending, Pending | InProgress | Deleted)
                    | (InProgress, InProgress | Pending | Completed | Deleted)
                    | (Completed, Completed | Deleted)
            );
            if !allowed {
                return Err(invalid("unsupported status transition"));
            }
        }

        let direct: BTreeSet<_> = next.blocked_by.iter().map(String::as_str).collect();
        if direct.len() != next.blocked_by.len() {
            return Err(invalid("duplicate prerequisite"));
        }
        for dependency in &direct {
            if !bounded_label(dependency, MAX_ID_BYTES)
                || self
                    .task(dependency)
                    .is_none_or(|task| task.status == Deleted)
            {
                return Err(invalid("missing or deleted prerequisite"));
            }
        }
        let mut pending: Vec<&str> = direct.into_iter().collect();
        let mut seen = BTreeSet::new();
        while let Some(dependency) = pending.pop() {
            if dependency == next.id {
                return Err(invalid("dependency cycle"));
            }
            if seen.insert(dependency) {
                if let Some(task) = self.task(dependency) {
                    pending.extend(task.blocked_by.iter().map(String::as_str));
                }
            }
        }
        if matches!(next.status, InProgress | Completed) && !self.prerequisites_complete(&next) {
            return Err(invalid("unfinished prerequisites"));
        }
        if next.status == Deleted
            && self
                .visible()
                .any(|task| task.blocked_by.contains(&next.id))
        {
            return Err(invalid("a live task still depends on this prerequisite"));
        }
        self.tasks.insert(next.id.clone(), next);
        Ok(())
    }

    /// Detect deterministic write-scope overlaps across active (pending/in_progress)
    /// tasks that are not ordered by a `blocked_by` dependency chain (ADR-0017).
    pub fn write_scope_warnings(&self) -> Vec<WriteScopeWarning> {
        Self::detect_write_scope_overlaps(&self.tasks)
    }

    /// Pure detector usable directly by `SessionProjectionRegistry` without
    /// rebuilding a full `TeamTaskBoard`.
    pub fn detect_write_scope_overlaps(
        tasks: &BTreeMap<String, TeamTaskSnapshot>,
    ) -> Vec<WriteScopeWarning> {
        let active: Vec<&TeamTaskSnapshot> = tasks
            .values()
            .filter(|t| {
                matches!(
                    t.status,
                    TeamTaskStatus::Pending | TeamTaskStatus::InProgress
                )
            })
            .collect();
        let depends = |from: &str, target: &str| -> bool {
            let mut stack: Vec<&str> = tasks
                .get(from)
                .map(|t| t.blocked_by.iter().map(String::as_str).collect())
                .unwrap_or_default();
            let mut visited = BTreeSet::new();
            while let Some(dep) = stack.pop() {
                if dep == target {
                    return true;
                }
                if visited.insert(dep) {
                    if let Some(t) = tasks.get(dep) {
                        stack.extend(t.blocked_by.iter().map(String::as_str));
                    }
                }
            }
            false
        };
        let mut warnings = Vec::new();
        for i in 0..active.len() {
            for j in (i + 1)..active.len() {
                let a = active[i];
                let b = active[j];
                if depends(&a.id, &b.id) || depends(&b.id, &a.id) {
                    continue;
                }
                for sa in &a.write_scopes {
                    for sb in &b.write_scopes {
                        if scopes_overlap(sa, sb) {
                            warnings.push(WriteScopeWarning {
                                task_a: a.id.clone(),
                                task_b: b.id.clone(),
                                scope_a: sa.clone(),
                                scope_b: sb.clone(),
                            });
                        }
                    }
                }
            }
        }
        warnings
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WriteScopeWarning {
    pub task_a: String,
    pub task_b: String,
    pub scope_a: String,
    pub scope_b: String,
}

fn normalize_scope_path(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_matches('/')
        .to_string();
    trimmed
}

fn scopes_overlap(a: &str, b: &str) -> bool {
    let na = normalize_scope_path(a);
    let nb = normalize_scope_path(b);
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    na == nb
        || na
            .strip_prefix(&nb)
            .is_some_and(|rest| rest.starts_with('/'))
        || nb
            .strip_prefix(&na)
            .is_some_and(|rest| rest.starts_with('/'))
}
