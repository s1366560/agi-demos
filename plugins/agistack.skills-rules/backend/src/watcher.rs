//! Lightweight cross-platform skill directory watcher & synchronous
//! host-mutation invalidator (zero external OS-watcher crates).
//!
//! Tracks depth-1 stat fingerprints for existing skill roots and nearest
//! existing ancestor segments for missing roots, bounded to a 128-project LRU.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use agistack_plugin_sdk::native::{PrincipalContext, ScopedHostApi};
use agistack_skill_core::is_potential_skill_rel_path;
use agistack_skills_rules_contracts::TOPIC_SKILLS_CHANGED;
use serde_json::json;

use crate::skills::{default_user_skill_roots, SkillCatalog};

const MAX_WATCHED_PROJECTS: usize = 128;
const POLL_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
struct RootFingerprint {
    exists: bool,
    entries: Vec<(String, u64, u64, bool)>,
}

#[derive(Default)]
struct WatchState {
    lru_order: VecDeque<PathBuf>,
    projects: BTreeMap<PathBuf, BTreeMap<PathBuf, RootFingerprint>>,
    extra_dirs: BTreeMap<PathBuf, RootFingerprint>,
}

#[derive(Clone)]
pub(crate) struct SkillWatchManager {
    state: Arc<Mutex<WatchState>>,
    generation: Arc<AtomicU64>,
    unhealthy: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
}

impl Default for SkillWatchManager {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(WatchState::default())),
            generation: Arc::new(AtomicU64::new(1)),
            unhealthy: Arc::new(AtomicBool::new(false)),
            stopped: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl SkillWatchManager {
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn is_healthy(&self) -> bool {
        !self.unhealthy.load(Ordering::Acquire)
    }

    /// Register non-cloud user skill directories (`~/.agistack/skills`, `~/.agents/skills`)
    /// so external edits to user skills also trigger hot-reload notifications.
    pub fn watch_user_roots(&self, is_cloud: bool) {
        if is_cloud {
            return;
        }
        let dirs: Vec<(PathBuf, RootFingerprint)> = default_user_skill_roots(false)
            .into_iter()
            .map(|(dir, _, _, _)| {
                let fp = fingerprint_root(&dir);
                (dir, fp)
            })
            .collect();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for (dir, fp) in dirs {
            guard.extra_dirs.insert(dir, fp);
        }
    }

    /// Register or refresh a workspace root in the bounded 128-project LRU.
    pub fn watch_project(&self, project_root: &Path) {
        let dirs = candidate_skill_dirs(project_root);
        let snapshots: BTreeMap<PathBuf, RootFingerprint> = dirs
            .into_iter()
            .map(|dir| {
                let fp = fingerprint_root(&dir);
                (dir, fp)
            })
            .collect();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = project_root.to_path_buf();
        guard.lru_order.retain(|p| p != &key);
        guard.lru_order.push_back(key.clone());
        guard.projects.insert(key, snapshots);
        while guard.lru_order.len() > MAX_WATCHED_PROJECTS {
            if let Some(evicted) = guard.lru_order.pop_front() {
                guard.projects.remove(&evicted);
            }
        }
    }

    /// Synchronously invalidate caches when the host executes `write`/`edit`/`patch`
    /// on a path that could create, modify, or remove a skill catalog file.
    pub fn observe_host_mutation(&self, mutated_path: &str) -> bool {
        let normalized = mutated_path.replace('\\', "/");
        for (marker, skip_system) in [
            ("/.agistack/skills/", true),
            ("/.dsh/skills/", false),
            ("/.agents/skills/", false),
            (".agistack/skills/", true),
            (".dsh/skills/", false),
            (".agents/skills/", false),
        ] {
            if let Some((_, rel)) = normalized.split_once(marker) {
                let segments: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
                if is_potential_skill_rel_path(&segments, skip_system) {
                    self.bump_generation();
                    return true;
                }
            }
        }
        false
    }

    pub fn bump_generation(&self) -> u64 {
        self.generation
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1)
    }

    /// Poll all watched projects and user roots once; returns true if any skill root
    /// or missing-root ancestor changed since the previous fingerprint.
    pub fn poll_once(&self) -> bool {
        let (targets, extra_targets) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let projects: Vec<(PathBuf, BTreeMap<PathBuf, RootFingerprint>)> = guard
                .projects
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let extras: Vec<(PathBuf, RootFingerprint)> = guard
                .extra_dirs
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            (projects, extras)
        };
        if targets.is_empty() && extra_targets.is_empty() {
            return false;
        }
        let mut changed = false;
        let mut updates = Vec::new();
        for (project, prev_map) in targets {
            let mut next_map = BTreeMap::new();
            for (dir, prev_fp) in prev_map {
                let next_fp = fingerprint_root(&dir);
                if next_fp != prev_fp {
                    changed = true;
                }
                next_map.insert(dir, next_fp);
            }
            updates.push((project, next_map));
        }
        let mut extra_updates = Vec::new();
        for (dir, prev_fp) in extra_targets {
            let next_fp = fingerprint_root(&dir);
            if next_fp != prev_fp {
                changed = true;
            }
            extra_updates.push((dir, next_fp));
        }
        if changed {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            for (project, next_map) in updates {
                if guard.projects.contains_key(&project) {
                    guard.projects.insert(project, next_map);
                }
            }
            for (dir, next_fp) in extra_updates {
                if guard.extra_dirs.contains_key(&dir) {
                    guard.extra_dirs.insert(dir, next_fp);
                }
            }
            self.bump_generation();
        }
        changed
    }

    /// Spawn a cooperative background polling loop that stops automatically
    /// when `host.is_current()` becomes false or `stop()` is called.
    pub fn start_background_loop(&self, host: ScopedHostApi, skills: SkillCatalog) {
        let mgr = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(POLL_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                if mgr.stopped.load(Ordering::Acquire) || !host.is_current() {
                    break;
                }
                let poll_mgr = mgr.clone();
                let changed = tokio::task::spawn_blocking(move || poll_mgr.poll_once())
                    .await
                    .unwrap_or_else(|_| {
                        mgr.unhealthy.store(true, Ordering::Release);
                        false
                    });
                if changed && host.is_current() {
                    let s = skills.clone();
                    let _ = tokio::task::spawn_blocking(move || s.reload()).await;
                    let _ = host
                        .events_publish(
                            &PrincipalContext::system(),
                            TOPIC_SKILLS_CHANGED,
                            json!({ "reason": "fs_watch", "generation": mgr.generation() }),
                        )
                        .await;
                }
            }
        });
    }
}

fn candidate_skill_dirs(project_root: &Path) -> Vec<PathBuf> {
    vec![
        project_root.join(".agistack").join("skills"),
        project_root.join(".dsh").join("skills"),
        project_root.join(".agents").join("skills"),
    ]
}

fn fingerprint_root(dir: &Path) -> RootFingerprint {
    let Ok(rd) = std::fs::read_dir(dir) else {
        // Missing root: track existence of nearest ancestor segment so creating
        // `.agents/skills/` later triggers an immediate transition!
        let mut entries = Vec::new();
        let mut cur = dir.parent();
        let mut depth = 0usize;
        while let Some(p) = cur {
            if depth >= 3 {
                break;
            }
            let exists = p.is_dir();
            let mtime = file_mtime_nanos(p);
            entries.push((p.to_string_lossy().into_owned(), mtime, 0, exists));
            if exists {
                break;
            }
            cur = p.parent();
            depth += 1;
        }
        return RootFingerprint {
            exists: false,
            entries,
        };
    };

    let mut entries = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            let skill_md = path.join("SKILL.md");
            if skill_md.is_file() && !skill_md.is_symlink() {
                let (mtime, len) = file_stat(&skill_md);
                entries.push((format!("{name}/SKILL.md"), mtime, len, true));
            }
        } else if path.is_file()
            && path
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            let (mtime, len) = file_stat(&path);
            entries.push((name, mtime, len, false));
        }
    }
    entries.sort();
    RootFingerprint {
        exists: true,
        entries,
    }
}

fn file_mtime_nanos(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

fn file_stat(path: &Path) -> (u64, u64) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (0, 0);
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    (mtime, meta.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watcher_detects_missing_root_creation_and_file_edits() {
        let tmp = std::env::temp_dir().join(format!("agistack-watch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mgr = SkillWatchManager::default();
        mgr.watch_project(&tmp);
        assert!(!mgr.poll_once());

        let skill_dir = tmp.join(".agents/skills/demo-watch");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo-watch\ndescription: v1\n---\nbody v1",
        )
        .unwrap();
        assert!(mgr.poll_once());
        assert!(!mgr.poll_once());

        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo-watch\ndescription: v2 longer\n---\nbody v2 extended",
        )
        .unwrap();
        assert!(mgr.poll_once());

        assert!(mgr.observe_host_mutation("/repo/.agistack/skills/foo/SKILL.md"));
        assert!(!mgr.observe_host_mutation("/repo/src/main.rs"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
