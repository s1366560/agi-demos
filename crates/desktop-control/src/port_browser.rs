//! Host-enforced isolated browser preview-to-commit binding, single-use
//! `ConsentToken` verification, and epoch-guarded `browser.commit` dispatch
//! for [`DesktopControlPort`].

use std::collections::HashMap;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};

use agistack_runtime::{DesktopBrowserRequest, DesktopBrowserResponse, DesktopLeaseScope};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::port::DesktopControlPort;

const BROWSER_PREVIEW_TTL: Duration = Duration::from_secs(60);
const MAX_BROWSER_PREVIEW_ENTRIES: usize = 1024;
const BROWSER_RELEASE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub(crate) struct BrowserPreviewBinding {
    pub(crate) plugin_id: String,
    pub(crate) generation: u64,
    pub(crate) session_id: String,
    pub(crate) control_id: String,
    pub(crate) action: String,
    pub(crate) epoch: u64,
    pub(crate) preview_image_sha256: Option<[u8; 32]>,
    pub(crate) consented_request_hash: Option<String>,
    pub(crate) expires_at: Instant,
}

pub(crate) struct CommitBindingCheck<'a> {
    pub(crate) plugin_id: &'a str,
    pub(crate) generation: u64,
    pub(crate) session_id: &'a str,
    pub(crate) control_id: &'a str,
    pub(crate) action: &'a str,
    pub(crate) request_hash: &'a str,
    pub(crate) current_epoch: u64,
}

/// Host-side registry binding `browser.preview` results to `consent_request`
/// and `browser.commit` so a plugin cannot reuse a consent token minted for
/// another control, action, session, or unpreviewed target.
#[derive(Default)]
pub(crate) struct BrowserPreviewRegistry {
    entries: StdMutex<HashMap<(String, String, String), BrowserPreviewBinding>>,
}

fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(input);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn preview_image_digest(raw_b64: Option<&str>) -> Option<[u8; 32]> {
    raw_b64
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sha256_bytes(s.as_bytes()))
}

impl BrowserPreviewRegistry {
    pub(crate) fn new() -> Self {
        Self {
            entries: StdMutex::new(HashMap::new()),
        }
    }

    pub(crate) fn is_already_previewed(
        &self,
        plugin_id: &str,
        session_id: &str,
        control_id: &str,
    ) -> bool {
        let now = Instant::now();
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, v| v.expires_at > now);
        guard.contains_key(&(
            plugin_id.to_string(),
            session_id.to_string(),
            control_id.to_string(),
        ))
    }

    pub(crate) fn record_preview(&self, binding: BrowserPreviewBinding) {
        let now = Instant::now();
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, v| v.expires_at > now);
        if guard.len() >= MAX_BROWSER_PREVIEW_ENTRIES {
            if let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, v)| v.expires_at)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest);
            }
        }
        let key = (
            binding.plugin_id.clone(),
            binding.session_id.clone(),
            binding.control_id.clone(),
        );
        guard.insert(key, binding);
    }

    /// Stamps `consented_request_hash` onto the matching Host-tracked browser
    /// preview when a `browser_*` consent proposal is approved.
    pub(crate) fn bind_approved_consent(
        &self,
        plugin_id: &str,
        generation: u64,
        action_kind: &str,
        epoch: u64,
        preview_image_b64: Option<&str>,
        request_hash: &str,
    ) -> bool {
        let Some(browser_action) = action_kind.strip_prefix("browser_") else {
            return false;
        };
        let proposal_img = preview_image_digest(preview_image_b64);
        let now = Instant::now();
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, v| v.expires_at > now);

        let matching_keys: Vec<(String, String, String)> = guard
            .iter()
            .filter(|(_, b)| {
                b.plugin_id == plugin_id
                    && b.generation == generation
                    && b.epoch == epoch
                    && b.action == browser_action
                    && b.consented_request_hash.is_none()
                    && b.preview_image_sha256 == proposal_img
            })
            .map(|(k, _)| k.clone())
            .collect();

        if matching_keys.len() == 1 {
            if let Some(entry) = guard.get_mut(&matching_keys[0]) {
                entry.consented_request_hash = Some(request_hash.to_string());
                return true;
            }
        }
        false
    }

    /// Verifies that the requested commit matches a live Host-recorded preview &
    /// approved consent binding, consuming it on success.
    pub(crate) fn take_verified_binding(
        &self,
        check: &CommitBindingCheck<'_>,
    ) -> Result<(), String> {
        let now = Instant::now();
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, v| v.expires_at > now);

        let key = (
            check.plugin_id.to_string(),
            check.session_id.to_string(),
            check.control_id.to_string(),
        );
        let Some(entry) = guard.get(&key) else {
            return Err(
                "browser_commit_not_previewed: target control must be previewed before commit"
                    .into(),
            );
        };
        if entry.generation != check.generation {
            return Err("browser_commit_generation_mismatch".into());
        }
        if entry.epoch != check.current_epoch {
            guard.remove(&key);
            return Err("browser_commit_stale_epoch".into());
        }
        if entry.action != check.action {
            return Err("browser_commit_action_mismatch".into());
        }
        if entry.consented_request_hash.as_deref() != Some(check.request_hash) {
            return Err("browser_commit_request_hash_not_consented".into());
        }
        guard.remove(&key);
        Ok(())
    }

    pub(crate) fn clear_session(&self, plugin_id: &str, session_id: &str) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|(pid, sid, _), _| !(pid == plugin_id && sid == session_id));
    }

    pub(crate) fn clear_generation(&self, plugin_id: &str, generation: u64) -> bool {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let before = guard.len();
        guard.retain(|_, v| !(v.plugin_id == plugin_id && v.generation == generation));
        guard.len() < before
    }

    pub(crate) fn clear_plugin(&self, plugin_id: &str) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|(pid, _, _), _| pid != plugin_id);
    }
}

impl DesktopControlPort {
    pub(crate) async fn release_browser_controls_if_previewed(&self, scope: &DesktopLeaseScope) {
        if self
            .browser_previews
            .clear_generation(&scope.plugin_id, scope.generation)
            && self.bridge.is_connected()
        {
            let _ = tokio::time::timeout(
                BROWSER_RELEASE_TIMEOUT,
                self.bridge
                    .request("browser.release", Some(scope), json!({})),
            )
            .await;
        }
    }

    pub(crate) async fn execute_browser_call(
        &self,
        scope: DesktopLeaseScope,
        request: DesktopBrowserRequest,
    ) -> DesktopBrowserResponse {
        self.arbiter.register_lease(&scope);
        match request {
            DesktopBrowserRequest::Open {
                url,
                session_id,
                title,
            } => {
                if url.trim().is_empty() {
                    return DesktopBrowserResponse::err(
                        "browser open requires a non-empty https URL",
                    );
                }
                self.forward_browser_rpc(
                    "browser.open",
                    &scope,
                    json!({
                        "url": url,
                        "session_id": session_id,
                        "title": title,
                    }),
                )
                .await
            }
            DesktopBrowserRequest::Locate {
                session_id,
                query,
                selector,
            } => {
                if session_id.trim().is_empty() {
                    return DesktopBrowserResponse::err(
                        "browser locate requires a non-empty session_id",
                    );
                }
                self.browser_previews
                    .clear_session(&scope.plugin_id, &session_id);
                self.forward_browser_rpc(
                    "browser.locate",
                    &scope,
                    json!({
                        "session_id": session_id,
                        "query": query,
                        "selector": selector,
                    }),
                )
                .await
            }
            DesktopBrowserRequest::Preview {
                session_id,
                control_id,
                action,
                value,
            } => {
                if session_id.trim().is_empty() {
                    return DesktopBrowserResponse::err(
                        "browser preview requires a non-empty session_id",
                    );
                }
                if let Some(cid) = control_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    if self.browser_previews.is_already_previewed(
                        &scope.plugin_id,
                        &session_id,
                        cid,
                    ) {
                        self.release_browser_controls_if_previewed(&scope).await;
                        return DesktopBrowserResponse::err(
                            "browser_preview_already_locked: control already previewed; re-locate a fresh control_id",
                        );
                    }
                }
                let epoch_before = self.arbiter.current_epoch();
                let resp = self
                    .forward_browser_rpc(
                        "browser.preview",
                        &scope,
                        json!({
                            "session_id": session_id,
                            "control_id": control_id,
                            "action": action,
                            "value": value,
                        }),
                    )
                    .await;
                if resp.ok {
                    if self.arbiter.current_epoch() != epoch_before {
                        if self.bridge.is_connected() {
                            let _ = tokio::time::timeout(
                                BROWSER_RELEASE_TIMEOUT,
                                self.bridge
                                    .request("browser.release", Some(&scope), json!({})),
                            )
                            .await;
                        }
                        return DesktopBrowserResponse::err("aborted_by_epoch_bump");
                    }
                    let resolved_cid = resp
                        .data
                        .get("control_id")
                        .and_then(Value::as_str)
                        .or(control_id.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let resolved_action = resp
                        .data
                        .get("action")
                        .and_then(Value::as_str)
                        .or(action.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    if let (Some(cid), Some(act)) = (resolved_cid, resolved_action) {
                        let preview_img_sha = preview_image_digest(
                            resp.data
                                .get("preview_image_base64")
                                .and_then(Value::as_str),
                        );
                        self.browser_previews.record_preview(BrowserPreviewBinding {
                            plugin_id: scope.plugin_id.clone(),
                            generation: scope.generation,
                            session_id,
                            control_id: cid,
                            action: act,
                            epoch: epoch_before,
                            preview_image_sha256: preview_img_sha,
                            consented_request_hash: None,
                            expires_at: Instant::now() + BROWSER_PREVIEW_TTL,
                        });
                    }
                }
                resp
            }
            DesktopBrowserRequest::Commit {
                session_id,
                control_id,
                action,
                request_hash,
                consent_token,
            } => {
                self.execute_browser_commit(
                    &scope,
                    session_id,
                    control_id,
                    action,
                    request_hash,
                    consent_token,
                )
                .await
            }
            DesktopBrowserRequest::Close { session_id } => {
                let trimmed = session_id.trim();
                if trimmed.is_empty() || trimmed == "default" {
                    return DesktopBrowserResponse::err(
                        "browser close requires an explicit non-default session_id",
                    );
                }
                self.browser_previews
                    .clear_session(&scope.plugin_id, trimmed);
                self.forward_browser_rpc("browser.close", &scope, json!({ "session_id": trimmed }))
                    .await
            }
        }
    }

    async fn execute_browser_commit(
        &self,
        scope: &DesktopLeaseScope,
        session_id: String,
        control_id: String,
        action: String,
        request_hash: String,
        consent_token: String,
    ) -> DesktopBrowserResponse {
        if session_id.trim().is_empty() || control_id.trim().is_empty() || action.trim().is_empty()
        {
            return DesktopBrowserResponse::err(
                "browser commit requires non-empty session_id, control_id, and action",
            );
        }

        let mut epoch_rx = self.arbiter.subscribe_epoch();
        let current_epoch = *epoch_rx.borrow_and_update();

        // 1. Unconditional Host-side fail-closed ConsentToken verification BEFORE Electron IPC.
        if let Err(err) = self.consent.verify_and_consume(
            &scope.plugin_id,
            &request_hash,
            current_epoch,
            &consent_token,
        ) {
            return DesktopBrowserResponse::err(format!("consent_token_rejected: {err}"));
        }

        // 2. Verify the approved request_hash is bound to this exact previewed
        //    (plugin_id, generation, session_id, control_id, action, epoch).
        if let Err(err) = self
            .browser_previews
            .take_verified_binding(&CommitBindingCheck {
                plugin_id: &scope.plugin_id,
                generation: scope.generation,
                session_id: &session_id,
                control_id: &control_id,
                action: &action,
                request_hash: &request_hash,
                current_epoch,
            })
        {
            self.release_browser_controls_if_previewed(scope).await;
            return DesktopBrowserResponse::err(err);
        }

        if self.arbiter.current_epoch() != current_epoch {
            return DesktopBrowserResponse::err("aborted_by_epoch_bump");
        }

        if !self.bridge.is_connected() {
            return DesktopBrowserResponse::err("desktop surface bridge is not connected");
        }

        let params = json!({
            "session_id": session_id,
            "control_id": control_id,
            "action": action,
            "request_hash": request_hash,
            "consent_verified": true,
            "epoch": current_epoch,
        });

        let bridge_req = self.bridge.request("browser.commit", Some(scope), params);
        tokio::pin!(bridge_req);
        let outcome = loop {
            tokio::select! {
                biased;
                changed = epoch_rx.changed() => {
                    if changed.is_err() || *epoch_rx.borrow_and_update() != current_epoch {
                        let _ = tokio::time::timeout(
                            BROWSER_RELEASE_TIMEOUT,
                            self.bridge.request("browser.release", Some(scope), json!({})),
                        )
                        .await;
                        return DesktopBrowserResponse::err("aborted_by_epoch_bump");
                    }
                }
                res = &mut bridge_req => break res,
            }
        };

        match outcome {
            Ok(data) => DesktopBrowserResponse::ok(data),
            Err(err) => DesktopBrowserResponse::err(err),
        }
    }

    async fn forward_browser_rpc(
        &self,
        method: &str,
        scope: &DesktopLeaseScope,
        params: Value,
    ) -> DesktopBrowserResponse {
        if !self.bridge.is_connected() {
            return DesktopBrowserResponse::err("desktop surface bridge is not connected");
        }
        match self.bridge.request(method, Some(scope), params).await {
            Ok(data) => DesktopBrowserResponse::ok(data),
            Err(err) => DesktopBrowserResponse::err(err),
        }
    }
}
