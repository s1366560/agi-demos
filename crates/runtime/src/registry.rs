//! Short registry locks protect each table. A shared publication bit makes
//! the complete set of draft tables visible in a single release operation.
//! The draft is selected only while polling the transaction future. No guard
//! or thread identity is held across a yield or an executor thread change.
use std::cell::Cell;
use std::collections::BTreeSet;
use std::future::{poll_fn, Future};
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::EffectStack;

thread_local! {
    static CURRENT: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn in_lifecycle_view() -> bool {
    CURRENT.get() != 0
}

struct Reset(usize);

impl Drop for Reset {
    fn drop(&mut self) {
        CURRENT.set(self.0);
    }
}

#[derive(Default)]
pub(crate) struct Branch {
    pub(crate) rows: BTreeSet<String>,
    pub(crate) published: AtomicBool,
    pub(crate) enabled: AtomicBool,
    created: Mutex<Vec<EffectStack>>,
    retiring: Mutex<Vec<EffectStack>>,
}

impl Branch {
    pub(crate) fn for_rows<'a>(rows: impl Iterator<Item = &'a str>) -> Self {
        Self {
            rows: rows.map(str::to_owned).collect(),
            ..Self::default()
        }
    }

    pub(crate) fn selected(&self) -> bool {
        CURRENT.get() == std::ptr::from_ref(self).addr()
    }

    pub(crate) async fn run<F: Future>(&self, future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        poll_fn(|cx| {
            let _reset = Reset(CURRENT.replace(std::ptr::from_ref(self).addr()));
            future.as_mut().poll(cx)
        })
        .await
    }

    pub(crate) fn track(&self, effects: &EffectStack) {
        self.created
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(effects.clone());
    }

    pub(crate) fn tracks(&self, effects: &EffectStack) -> bool {
        self.created
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|item| item.same_stack(effects))
    }

    pub(crate) fn retire(&self, effects: &EffectStack) -> bool {
        if self.tracks(effects) {
            return false;
        }
        // Remove registrations only in the draft. The actual old fiber,
        // including callbacks, stays fully usable by committed readers.
        effects.detach_registrations();
        self.retiring
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(effects.clone());
        true
    }

    pub(crate) fn cleanup(&self, commit: bool) -> Vec<EffectStack> {
        let mut created =
            std::mem::take(&mut *self.created.lock().unwrap_or_else(|e| e.into_inner()));
        let retired = std::mem::take(&mut *self.retiring.lock().unwrap_or_else(|e| e.into_inner()));
        if commit {
            retired
        } else {
            created.reverse();
            created
        }
    }
}

#[derive(Default)]
struct Tables<T> {
    active: T,
    draft: Option<(Arc<Branch>, T)>,
}

impl<T> Tables<T> {
    fn select(&self) -> bool {
        self.draft.as_ref().is_some_and(|(branch, _)| {
            branch.published.load(Ordering::Acquire) || branch.selected()
        })
    }
}

#[derive(Default)]
pub(crate) struct Registry<T>(RwLock<Tables<T>>);

pub(crate) struct Read<'a, T>(RwLockReadGuard<'a, Tables<T>>, bool);
pub(crate) struct Write<'a, T>(RwLockWriteGuard<'a, Tables<T>>, bool);

impl<T> Write<'_, T> {
    /// The committed table before a staged change to this row. Holding the
    /// write guard excludes both the start and the physical end of a draft.
    pub(crate) fn original_for(&self, row: &str) -> Option<&T> {
        let (branch, _) = self.0.draft.as_ref()?;
        branch.rows.contains(row).then_some(&self.0.active)
    }
}

impl<T> Deref for Read<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        if self.1 {
            &self.0.draft.as_ref().expect("selected draft").1
        } else {
            &self.0.active
        }
    }
}

impl<T> Deref for Write<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        if self.1 {
            &self.0.draft.as_ref().expect("selected draft").1
        } else {
            &self.0.active
        }
    }
}

impl<T> DerefMut for Write<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        if self.1 {
            &mut self.0.draft.as_mut().expect("selected draft").1
        } else {
            &mut self.0.active
        }
    }
}

impl<T> Registry<T> {
    pub(crate) fn committed(&self) -> Read<'_, T> {
        Read(self.0.read().unwrap_or_else(|e| e.into_inner()), false)
    }

    pub(crate) fn read(&self) -> Result<Read<'_, T>, PoisonError<()>> {
        let guard = self.0.read().map_err(|_| PoisonError::new(()))?;
        let selected = guard.select();
        Ok(Read(guard, selected))
    }

    pub(crate) fn write(&self) -> Result<Write<'_, T>, PoisonError<()>> {
        let guard = self.0.write().map_err(|_| PoisonError::new(()))?;
        let selected = guard.select();
        Ok(Write(guard, selected))
    }

    /// Non-transactional listeners and host-side revocations must survive a
    /// concurrent publication. An edit in the transaction touches only its draft.
    pub(crate) fn edit(&self, f: impl Fn(&mut T)) {
        if let Ok(mut state) = self.0.write() {
            if !state.select() {
                f(&mut state.active);
            }
            if let Some((_, draft)) = &mut state.draft {
                f(draft);
            }
        }
    }

    pub(crate) fn current(&self) -> Option<Arc<Branch>> {
        let guard = self.0.read().ok()?;
        let (branch, _) = guard.draft.as_ref()?;
        branch.selected().then(|| Arc::clone(branch))
    }

    pub(crate) fn busy(&self) -> bool {
        self.0.read().map_or(true, |state| {
            state.draft.as_ref().is_some_and(|(branch, _)| {
                branch.enabled.load(Ordering::Acquire) && !state.select()
            })
        })
    }

    pub(crate) fn begin(&self, branch: &Arc<Branch>) -> Result<(), crate::RuntimeError>
    where
        T: Clone,
    {
        let mut state = self
            .0
            .write()
            .map_err(|_| crate::RuntimeError::Other("registry poisoned".into()))?;
        if state.draft.is_some() {
            return Err(crate::RuntimeError::Other(
                "registry transaction already pending".into(),
            ));
        }
        state.draft = Some((Arc::clone(branch), state.active.clone()));
        Ok(())
    }

    pub(crate) fn finish(&self, branch: &Arc<Branch>) {
        let mut state = self.0.write().unwrap_or_else(|e| e.into_inner());
        if !state
            .draft
            .as_ref()
            .is_some_and(|(owner, _)| Arc::ptr_eq(owner, branch))
        {
            return;
        }
        if let Some((_, mut data)) = state.draft.take() {
            if branch.published.load(Ordering::Acquire) {
                std::mem::swap(&mut state.active, &mut data);
            }
            drop(state);
            drop(data);
        }
    }
}
