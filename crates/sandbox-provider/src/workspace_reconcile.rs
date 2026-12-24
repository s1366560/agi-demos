//! Provider-layer workspace attachment reconciliation and single-writer fencing state machine
//! implementing RFC 0002 v1.2 section 5.1 step 4 (closing both the post-201 crash window and
//! the `delayed-create-after-empty-list` window).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::provider::{
    CloudSandboxProvider, SandboxCreateSpec, SandboxInstance, SandboxProviderResult,
};
use crate::provider_workspace::validate_volume_id;

/// Canonical sandbox metadata keys written before `POST /sandboxes` for durable reconciliation.
pub const META_TENANT_ID: &str = "agistack_tenant";
pub const META_PROJECT_ID: &str = "agistack_project";
pub const META_WORKSPACE_ID: &str = "agistack_workspace_id";
pub const META_VOLUME_ID: &str = "agistack_volume_id";
pub const META_CREATE_INTENT_ID: &str = "agistack_create_intent_id";
pub const META_LEASE_EPOCH: &str = "agistack_lease_epoch";
pub const META_ACCESS_MODE: &str = "agistack_access_mode";

/// Durable pre-create intent persisted in PG before invoking `POST /sandboxes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCreateIntent {
    pub intent_id: String,
    pub lease_epoch: i64,
    pub started_at_ms: u64,
}

/// Input parameters for provider-side workspace attachment reconciliation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceReconcileRequest {
    pub tenant_id: String,
    pub project_id: String,
    pub workspace_id: String,
    pub volume_id: String,
    pub known_active_sandbox_id: Option<String>,
    pub current_lease_epoch: i64,
    pub pending_intent: Option<PendingCreateIntent>,
    /// Condition B: true only when a provider-side proxy/gateway or native CubeSandbox version
    /// atomically rejects stale-epoch `POST /sandboxes` requests with HTTP `409`.
    pub provider_enforced_fencing: bool,
    /// When true (before `DELETE /volumes/{id}`), also terminate read-only mounts of `volume_id`.
    /// When false (takeover / new RW mount), preserve unrelated authorized read-only viewers.
    pub include_readonly_mounts: bool,
}

/// Input parameters for cleaning up a single read-only viewer's pending create intent
/// without disturbing active writers or unrelated read-only viewers sharing the volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadOnlyIntentReconcileRequest {
    pub tenant_id: String,
    pub project_id: String,
    pub workspace_id: String,
    pub volume_id: String,
    pub current_lease_epoch: i64,
    pub pending_intent: PendingCreateIntent,
    /// Condition B: true only when a provider-side proxy/gateway enforces epoch fencing.
    pub provider_enforced_fencing: bool,
}

/// Proven basis allowing a caller to clear `pending_create_intent_id` and proceed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconcileClearReason {
    /// No pending create intent existed and all known/stale attachments were confirmed terminated.
    NoPendingIntentAndClean,
    /// Condition A: the pending create intent was observed on `GET /sandboxes`, confirmed deleted
    /// via `DELETE /sandboxes/{id}`, and verified absent on a follow-up `GET /sandboxes`.
    ProviderConfirmedTerminal,
    /// Condition B: provider/gateway enforces epoch fencing so any delayed old-epoch create is
    /// guaranteed to be rejected with HTTP `409`.
    ProviderEnforcedFencing,
}

/// Retained evidence across retries of [`reconcile_workspace_attachments_stateful`].
///
/// If a reconciliation attempt observes the pending create intent, receives a confirmed
/// `DELETE /sandboxes/{id}`, and then fails transiently on the follow-up `GET /sandboxes`,
/// retaining this progress allows the next retry (once `GET /sandboxes` succeeds and shows
/// zero matching attachments) to complete Condition A instead of remaining wedged forever.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileProgress {
    pub observed_pending_intent_deleted: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confirmed_deleted_sandbox_ids: Vec<String>,
}

/// Fail-closed reconciliation decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum WorkspaceReconcileOutcome {
    /// Safe to clear `pending_create_intent_id` and initiate a new RW sandbox or delete the volume.
    Cleared {
        destroyed_sandbox_ids: Vec<String>,
        reason: ReconcileClearReason,
    },
    /// Ambiguous in-flight create or persistent attachment detected. Caller MUST remain in
    /// `lifecycle_state = reconciling`, retain `pending_create_intent_id`, and return `409`.
    HoldReconciling {
        reason: String,
        destroyed_sandbox_ids: Vec<String>,
        remaining_sandbox_ids: Vec<String>,
    },
}

/// Stamp canonical workspace reconciliation metadata onto a [`SandboxCreateSpec`].
pub fn apply_workspace_create_metadata(
    spec: &mut SandboxCreateSpec,
    project_id: &str,
    workspace_id: &str,
    volume_id: &str,
    intent_id: &str,
    lease_epoch: i64,
    read_only: bool,
) {
    spec.metadata
        .insert(META_PROJECT_ID.into(), project_id.to_string());
    spec.metadata
        .insert(META_WORKSPACE_ID.into(), workspace_id.to_string());
    spec.metadata
        .insert(META_VOLUME_ID.into(), volume_id.to_string());
    spec.metadata
        .insert(META_CREATE_INTENT_ID.into(), intent_id.to_string());
    spec.metadata
        .insert(META_LEASE_EPOCH.into(), lease_epoch.to_string());
    spec.metadata.insert(
        META_ACCESS_MODE.into(),
        if read_only { "read_only" } else { "read_write" }.into(),
    );
}

fn sandbox_matches_pending_intent(
    sbx: &SandboxInstance,
    req: &WorkspaceReconcileRequest,
    intent: &PendingCreateIntent,
) -> bool {
    let scope_compatible = sbx
        .metadata
        .get(META_TENANT_ID)
        .is_none_or(|t| t == &req.tenant_id)
        && sbx
            .metadata
            .get(META_PROJECT_ID)
            .is_none_or(|p| p == &req.project_id)
        && sbx
            .metadata
            .get(META_VOLUME_ID)
            .is_none_or(|v| v == &req.volume_id);
    if !scope_compatible {
        return false;
    }
    if let Some(meta_intent) = sbx.metadata.get(META_CREATE_INTENT_ID) {
        return meta_intent == &intent.intent_id;
    }
    // Fallback strictly when intent metadata is absent on an unknown/untagged orphan
    // that is NOT the previously known active sandbox AND carries the pending epoch.
    if req.known_active_sandbox_id.as_deref() == Some(sbx.sandbox_id.as_str()) {
        return false;
    }
    sbx.metadata
        .get(META_LEASE_EPOCH)
        .and_then(|v| v.parse::<i64>().ok())
        == Some(intent.lease_epoch)
        && (sbx
            .volume_mounts
            .iter()
            .any(|m| m.volume_id == req.volume_id && !m.read_only)
            || sbx.metadata.get(META_VOLUME_ID).map(String::as_str) == Some(req.volume_id.as_str()))
}

fn sandbox_should_terminate(sbx: &SandboxInstance, req: &WorkspaceReconcileRequest) -> bool {
    if req.known_active_sandbox_id.as_deref() == Some(sbx.sandbox_id.as_str()) {
        return true;
    }
    if let Some(ref intent) = req.pending_intent {
        if sandbox_matches_pending_intent(sbx, req, intent) {
            return true;
        }
    }

    let mounts_vol_rw = sbx
        .volume_mounts
        .iter()
        .any(|m| m.volume_id == req.volume_id && !m.read_only);
    if mounts_vol_rw {
        return true;
    }

    let mounts_vol_any = sbx
        .volume_mounts
        .iter()
        .any(|m| m.volume_id == req.volume_id);
    if req.include_readonly_mounts && mounts_vol_any {
        return true;
    }

    // Catch still-creating (`unknown`) sandboxes whose `volumeMounts` may not yet be populated
    // while `metadata` already tags the full `(tenant_id, project_id, workspace_id)` identity
    // or the unique scoped `volume_id`. Require exact tenant+project match on workspace identity
    // so sibling projects sharing a workspace ID are never terminated.
    let tagged_same_workspace = sbx.metadata.get(META_TENANT_ID).map(String::as_str)
        == Some(req.tenant_id.as_str())
        && sbx.metadata.get(META_PROJECT_ID).map(String::as_str) == Some(req.project_id.as_str())
        && sbx.metadata.get(META_WORKSPACE_ID).map(String::as_str)
            == Some(req.workspace_id.as_str())
        && sbx
            .metadata
            .get(META_VOLUME_ID)
            .is_none_or(|v| v == &req.volume_id);
    let tagged_same_volume =
        sbx.metadata.get(META_VOLUME_ID).map(String::as_str) == Some(req.volume_id.as_str());
    if tagged_same_workspace || tagged_same_volume {
        let is_ro_viewer = sbx
            .metadata
            .get(META_ACCESS_MODE)
            .is_some_and(|m| m == "read_only")
            || (mounts_vol_any && !mounts_vol_rw);
        if req.include_readonly_mounts || !is_ro_viewer {
            return true;
        }
    }

    false
}

fn sandbox_matches_readonly_pending_intent(
    sbx: &SandboxInstance,
    req: &ReadOnlyIntentReconcileRequest,
) -> bool {
    // Read-only viewer cleanup MUST NEVER terminate any writable sandbox.
    if sbx.volume_mounts.iter().any(|m| !m.read_only) {
        return false;
    }
    if sbx
        .metadata
        .get(META_ACCESS_MODE)
        .is_some_and(|m| m == "read_write")
    {
        return false;
    }
    let scope_compatible = sbx
        .metadata
        .get(META_TENANT_ID)
        .is_none_or(|t| t == &req.tenant_id)
        && sbx
            .metadata
            .get(META_PROJECT_ID)
            .is_none_or(|p| p == &req.project_id)
        && sbx
            .metadata
            .get(META_WORKSPACE_ID)
            .is_none_or(|w| w == &req.workspace_id)
        && sbx
            .metadata
            .get(META_VOLUME_ID)
            .is_none_or(|v| v == &req.volume_id);
    if !scope_compatible {
        return false;
    }
    if let Some(meta_intent) = sbx.metadata.get(META_CREATE_INTENT_ID) {
        return meta_intent == &req.pending_intent.intent_id;
    }
    sbx.metadata
        .get(META_LEASE_EPOCH)
        .and_then(|v| v.parse::<i64>().ok())
        == Some(req.pending_intent.lease_epoch)
        && (sbx
            .volume_mounts
            .iter()
            .any(|m| m.volume_id == req.volume_id && m.read_only)
            || sbx.metadata.get(META_VOLUME_ID).map(String::as_str) == Some(req.volume_id.as_str()))
}

struct ReconcileDecisionParams<'a> {
    volume_id: &'a str,
    known_active_sandbox_id: Option<&'a str>,
    current_lease_epoch: i64,
    pending_intent: Option<&'a PendingCreateIntent>,
    provider_enforced_fencing: bool,
}

async fn reconcile_with_matchers<FIntent, FTerminate>(
    provider: &dyn CloudSandboxProvider,
    params: ReconcileDecisionParams<'_>,
    progress: &mut ReconcileProgress,
    matches_intent: FIntent,
    should_terminate: FTerminate,
) -> SandboxProviderResult<WorkspaceReconcileOutcome>
where
    FIntent: Fn(&SandboxInstance) -> bool,
    FTerminate: Fn(&SandboxInstance) -> bool,
{
    validate_volume_id(params.volume_id)?;

    // Step 1: Query Cube-native `GET /sandboxes` (covers running, paused, and `unknown`).
    let remote = provider.list_remote_sandboxes().await?;
    let mut to_destroy: BTreeSet<String> = BTreeSet::new();
    let mut intent_matched_ids: BTreeSet<String> = BTreeSet::new();

    for sbx in &remote {
        if matches_intent(sbx) {
            intent_matched_ids.insert(sbx.sandbox_id.clone());
        }
        if should_terminate(sbx) {
            to_destroy.insert(sbx.sandbox_id.clone());
        }
    }

    // Always include non-empty `known_active_sandbox_id` in `to_destroy` even when omitted from
    // the initial `GET /sandboxes` list (e.g. list lag), so its deletion is recorded in
    // `destroyed_ids` and receives the same follow-up `GET /sandboxes` verification pass.
    if let Some(known_id) = params.known_active_sandbox_id {
        let trimmed = known_id.trim();
        if !trimmed.is_empty() {
            to_destroy.insert(trimmed.to_string());
        }
    }

    // Step 2: Terminate every matched sandbox; record confirmed deletions in `progress` BEFORE
    // running the follow-up list so a transient Step 3 error preserves Condition A evidence.
    let mut destroyed_this_pass = false;
    for id in &to_destroy {
        provider.destroy_sandbox(id).await?;
        destroyed_this_pass = true;
        if !progress.confirmed_deleted_sandbox_ids.contains(id) {
            progress.confirmed_deleted_sandbox_ids.push(id.clone());
        }
        if intent_matched_ids.contains(id) {
            progress.observed_pending_intent_deleted = true;
        }
    }

    // Step 3: Re-verify clean remote state whenever anything was terminated in this pass.
    if destroyed_this_pass {
        let after = provider.list_remote_sandboxes().await?;
        let remaining: Vec<String> = after
            .iter()
            .filter(|sbx| should_terminate(sbx))
            .map(|sbx| sbx.sandbox_id.clone())
            .collect();
        if !remaining.is_empty() {
            return Ok(WorkspaceReconcileOutcome::HoldReconciling {
                reason: format!(
                    "{} matching sandbox attachment(s) still visible after DELETE; holding fail-closed",
                    remaining.len()
                ),
                destroyed_sandbox_ids: progress.confirmed_deleted_sandbox_ids.clone(),
                remaining_sandbox_ids: remaining,
            });
        }
    }

    // Step 4: Evaluate strict RFC 0002 v1.2 clear conditions (Condition A or Condition B).
    let Some(intent) = params.pending_intent else {
        return Ok(WorkspaceReconcileOutcome::Cleared {
            destroyed_sandbox_ids: progress.confirmed_deleted_sandbox_ids.clone(),
            reason: ReconcileClearReason::NoPendingIntentAndClean,
        });
    };

    if progress.observed_pending_intent_deleted {
        return Ok(WorkspaceReconcileOutcome::Cleared {
            destroyed_sandbox_ids: progress.confirmed_deleted_sandbox_ids.clone(),
            reason: ReconcileClearReason::ProviderConfirmedTerminal,
        });
    }

    if params.provider_enforced_fencing && intent.lease_epoch < params.current_lease_epoch {
        return Ok(WorkspaceReconcileOutcome::Cleared {
            destroyed_sandbox_ids: progress.confirmed_deleted_sandbox_ids.clone(),
            reason: ReconcileClearReason::ProviderEnforcedFencing,
        });
    }

    // CRITICAL (delayed-create-after-empty-list): An empty `GET /sandboxes` list does NOT prove
    // an in-flight timed-out `POST /sandboxes` won't complete later unless provider-enforced
    // fencing is active AND `intent.lease_epoch < current_lease_epoch`.
    let detail = if params.provider_enforced_fencing {
        format!(
            "pending create intent '{}' epoch {} is not strictly older than current lease epoch {}; holding fail-closed reconciling until provider confirms termination",
            intent.intent_id, intent.lease_epoch, params.current_lease_epoch
        )
    } else {
        format!(
            "pending create intent '{}' (epoch {}) was not observed on provider and provider-enforced fencing is disabled; holding fail-closed reconciling to prevent delayed dual RW mount",
            intent.intent_id, intent.lease_epoch
        )
    };
    Ok(WorkspaceReconcileOutcome::HoldReconciling {
        reason: detail,
        destroyed_sandbox_ids: progress.confirmed_deleted_sandbox_ids.clone(),
        remaining_sandbox_ids: Vec::new(),
    })
}

/// Reconcile active/orphan/delayed sandbox attachments against Cube-native `GET /sandboxes`
/// before permitting a new RW sandbox mount or volume deletion (RFC 0002 v1.2 section 5.1 step 4).
pub async fn reconcile_workspace_attachments(
    provider: &dyn CloudSandboxProvider,
    req: &WorkspaceReconcileRequest,
) -> SandboxProviderResult<WorkspaceReconcileOutcome> {
    let mut progress = ReconcileProgress::default();
    reconcile_workspace_attachments_stateful(provider, req, &mut progress).await
}

/// Stateful variant of [`reconcile_workspace_attachments`] that updates `progress` immediately
/// after each confirmed `DELETE /sandboxes/{id}` so transient errors during the follow-up
/// `GET /sandboxes` verification pass do not lose Condition A terminal-deletion evidence.
pub async fn reconcile_workspace_attachments_stateful(
    provider: &dyn CloudSandboxProvider,
    req: &WorkspaceReconcileRequest,
    progress: &mut ReconcileProgress,
) -> SandboxProviderResult<WorkspaceReconcileOutcome> {
    reconcile_with_matchers(
        provider,
        ReconcileDecisionParams {
            volume_id: &req.volume_id,
            known_active_sandbox_id: req.known_active_sandbox_id.as_deref(),
            current_lease_epoch: req.current_lease_epoch,
            pending_intent: req.pending_intent.as_ref(),
            provider_enforced_fencing: req.provider_enforced_fencing,
        },
        progress,
        |sbx| {
            req.pending_intent
                .as_ref()
                .is_some_and(|intent| sandbox_matches_pending_intent(sbx, req, intent))
        },
        |sbx| sandbox_should_terminate(sbx, req),
    )
    .await
}

/// Reconcile ONLY a single read-only viewer's own pending create intent without matching or
/// terminating any active writer or unrelated read-only viewer sharing `req.volume_id`.
pub async fn reconcile_readonly_create_intent_stateful(
    provider: &dyn CloudSandboxProvider,
    req: &ReadOnlyIntentReconcileRequest,
    progress: &mut ReconcileProgress,
) -> SandboxProviderResult<WorkspaceReconcileOutcome> {
    reconcile_with_matchers(
        provider,
        ReconcileDecisionParams {
            volume_id: &req.volume_id,
            known_active_sandbox_id: None,
            current_lease_epoch: req.current_lease_epoch,
            pending_intent: Some(&req.pending_intent),
            provider_enforced_fencing: req.provider_enforced_fencing,
        },
        progress,
        |sbx| sandbox_matches_readonly_pending_intent(sbx, req),
        |sbx| sandbox_matches_readonly_pending_intent(sbx, req),
    )
    .await
}
