//! Clipboard-preserving paste guard using a UUID ownership marker.
//!
//! Before pasting text into a target window, [`ClipboardGuard`] snapshots the
//! user's current clipboard, writes the paste payload tagged with a fresh
//! UUID v4 ownership marker, and restores the original clipboard ONLY IF the
//! clipboard still carries that exact UUID ownership marker (and paste text)
//! when restore runs. Concurrent user copies are never clobbered.

use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Snapshot of system clipboard text and optional Host ownership marker.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardSnapshot {
    pub text: Option<String>,
    pub ownership_marker: Option<String>,
}

/// Outcome of attempting to restore the user's pre-paste clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardRestoreOutcome {
    RestoredOriginal,
    SkippedModifiedByUser,
}

/// Pluggable system clipboard backend supporting custom ownership markers.
#[async_trait]
pub trait ClipboardBackend: Send + Sync {
    async fn read_snapshot(&self) -> Result<ClipboardSnapshot, String>;
    async fn write_with_marker(&self, text: &str, marker: Option<&str>) -> Result<(), String>;
    async fn clear_clipboard(&self) -> Result<(), String>;
}

/// Guard holding a saved clipboard snapshot and its unique UUID v4 ownership marker.
pub struct ClipboardGuard {
    backend: Arc<dyn ClipboardBackend>,
    original: ClipboardSnapshot,
    pasted_text: String,
    marker: String,
}

impl ClipboardGuard {
    /// Captures the current clipboard and writes `text_to_paste` with a unique
    /// UUID ownership marker.
    pub async fn begin(
        backend: Arc<dyn ClipboardBackend>,
        text_to_paste: &str,
    ) -> Result<Self, String> {
        let original = backend.read_snapshot().await?;
        let marker = Uuid::new_v4().to_string();
        backend
            .write_with_marker(text_to_paste, Some(&marker))
            .await?;
        Ok(Self {
            backend,
            original,
            pasted_text: text_to_paste.to_string(),
            marker,
        })
    }

    /// Returns the UUID v4 ownership marker written for this paste operation.
    pub fn marker(&self) -> &str {
        &self.marker
    }

    /// Restores the original clipboard strictly when the clipboard still holds
    /// our UUID ownership marker and pasted text.
    pub async fn restore(self) -> Result<ClipboardRestoreOutcome, String> {
        let current = self.backend.read_snapshot().await?;
        let still_ours = current.ownership_marker.as_deref() == Some(self.marker.as_str())
            && current.text.as_deref() == Some(self.pasted_text.as_str());
        if !still_ours {
            return Ok(ClipboardRestoreOutcome::SkippedModifiedByUser);
        }

        match self.original.text.as_deref() {
            Some(orig_text) => {
                self.backend
                    .write_with_marker(orig_text, self.original.ownership_marker.as_deref())
                    .await?;
            }
            None => {
                self.backend.clear_clipboard().await?;
            }
        }
        Ok(ClipboardRestoreOutcome::RestoredOriginal)
    }
}

/// Executes `paste_op` with `text` staged on the clipboard and always runs
/// ownership-checked clipboard restoration afterward (even if `paste_op` fails).
pub async fn paste_preserving_clipboard<F, Fut, T>(
    backend: Arc<dyn ClipboardBackend>,
    text: &str,
    paste_op: F,
) -> Result<(T, ClipboardRestoreOutcome), String>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    let guard = ClipboardGuard::begin(backend, text).await?;
    let op_result = paste_op().await;
    let restore_result = guard.restore().await;
    match (op_result, restore_result) {
        (Ok(val), Ok(outcome)) => Ok((val, outcome)),
        (Err(op_err), _) => Err(op_err),
        (Ok(_), Err(restore_err)) => Err(restore_err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::DriverClipboardAdapter;
    use crate::driver_fake::FakeDesktopDriver;

    #[tokio::test]
    async fn clipboard_paste_restores_original_only_when_uuid_marker_matches() {
        // Case 1: Clipboard marker untouched -> original clipboard restored.
        let driver = Arc::new(FakeDesktopDriver::new());
        driver.set_clipboard_text(Some("original user text"));
        let backend: Arc<dyn ClipboardBackend> = Arc::new(DriverClipboardAdapter::new(Arc::clone(
            &driver,
        )
            as Arc<dyn crate::driver::DesktopNativeDriver>));

        let driver_during = Arc::clone(&driver);
        let (_, outcome) =
            paste_preserving_clipboard(Arc::clone(&backend), "pasted text", move || {
                let d = Arc::clone(&driver_during);
                async move {
                    let snap = d.clipboard_snapshot();
                    assert_eq!(snap.text.as_deref(), Some("pasted text"));
                    assert!(snap.ownership_marker.is_some());
                    Ok(())
                }
            })
            .await
            .unwrap();

        assert_eq!(outcome, ClipboardRestoreOutcome::RestoredOriginal);
        assert_eq!(
            driver.clipboard_snapshot().text.as_deref(),
            Some("original user text")
        );

        // Case 2: User copied new content concurrently during paste -> DO NOT clobber!
        driver.set_clipboard_text(Some("original before concurrent copy"));
        let driver_during2 = Arc::clone(&driver);
        let (_, outcome2) = paste_preserving_clipboard(backend, "pasted text", move || {
            let d = Arc::clone(&driver_during2);
            async move {
                // User copies something else (which clears our UUID ownership marker).
                d.simulate_user_clipboard_copy("user new secret copy");
                Ok(())
            }
        })
        .await
        .unwrap();

        assert_eq!(outcome2, ClipboardRestoreOutcome::SkippedModifiedByUser);
        assert_eq!(
            driver.clipboard_snapshot().text.as_deref(),
            Some("user new secret copy")
        );
    }
}
