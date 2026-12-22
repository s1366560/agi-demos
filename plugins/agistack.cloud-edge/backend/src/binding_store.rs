//! Persisted Cloud-Edge binding metadata, SSRF-guarded HTTP/WS policy builder,
//! and least-privilege inbound execution principal attenuation.

use std::collections::BTreeSet;
use std::time::Duration;

use agistack_net_guard::url::Url;
use agistack_net_guard::{NetGuardError, NetGuardPolicy, ValidatedHttpClient};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use serde::{Deserialize, Serialize};

pub(crate) const SECRET_CLOUD_AUTH_TOKEN: &str = "cloud_auth_token";
pub(crate) const STORAGE_CLOUD_BINDING: &str = "client/cloud_binding_v1";
pub(crate) const MAX_CLOUD_JSON_BYTES: usize = 4 * 1024 * 1024;
const CLOUD_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Strict allowlist of non-privileged domain permissions that inbound Cloud-to-Device
/// remote tasks are allowed to exercise on the local Host.
/// NEVER includes `"*"` or any `host:*` administrative permission.
const ALLOWED_INBOUND_PERMS: &[&str] = &[
    "agistack.agent-runtime:read",
    "agistack.agent-runtime:write",
    "agistack.cloud-edge:read",
];

#[derive(Clone, Debug)]
pub(crate) struct CloudBinding {
    pub cloud_url: String,
    pub token: String,
    pub user_id: String,
    pub owner: (String, String),
    pub owner_role: String,
    pub owner_permissions: BTreeSet<String>,
    pub scope: String,
    pub user_email: Option<String>,
    pub tenant_id: Option<String>,
    pub device_token_key_id: Option<String>,
    pub auth_required: bool,
}

/// Non-secret persisted binding metadata stored in `ScopedStoragePort`.
/// Secret bearer credentials (`as_dev_` / JWT) are stored exclusively in `ScopedSecretPort`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PersistedCloudBinding {
    pub cloud_url: String,
    pub device_name: String,
    pub user_id: String,
    #[serde(default)]
    pub user_email: Option<String>,
    #[serde(default)]
    pub tenant_id: Option<String>,
    pub owner_tenant_id: String,
    pub owner_user_id: String,
    #[serde(default = "default_member_role")]
    pub owner_role: String,
    #[serde(default)]
    pub owner_permissions: Vec<String>,
    pub scope: String,
    #[serde(default)]
    pub device_token_key_id: Option<String>,
    #[serde(default)]
    pub auth_required: bool,
}

fn default_member_role() -> String {
    "member".into()
}

impl PersistedCloudBinding {
    pub(crate) fn from_binding(binding: &CloudBinding, device_name: String) -> Self {
        Self {
            cloud_url: binding.cloud_url.clone(),
            device_name,
            user_id: binding.user_id.clone(),
            user_email: binding.user_email.clone(),
            tenant_id: binding.tenant_id.clone(),
            owner_tenant_id: binding.owner.0.clone(),
            owner_user_id: binding.owner.1.clone(),
            owner_role: binding.owner_role.clone(),
            owner_permissions: binding.owner_permissions.iter().cloned().collect(),
            scope: binding.scope.clone(),
            device_token_key_id: binding.device_token_key_id.clone(),
            auth_required: binding.auth_required,
        }
    }

    pub(crate) fn into_binding(self, token: String) -> CloudBinding {
        CloudBinding {
            cloud_url: self.cloud_url,
            token,
            user_id: self.user_id,
            owner: (self.owner_tenant_id, self.owner_user_id),
            owner_role: self.owner_role,
            owner_permissions: self.owner_permissions.into_iter().collect(),
            scope: self.scope,
            user_email: self.user_email,
            tenant_id: self.tenant_id,
            device_token_key_id: self.device_token_key_id,
            auth_required: self.auth_required,
        }
    }
}

pub(crate) async fn save_persisted_binding_metadata(
    host: &ScopedHostApi,
    binding: &CloudBinding,
    device_name: &str,
) -> RuntimeResult<()> {
    let persisted = PersistedCloudBinding::from_binding(binding, device_name.to_string());
    let val = serde_json::to_value(&persisted)
        .map_err(|e| RuntimeError::Other(format!("serialize cloud binding: {e}")))?;
    host.storage_set("default", STORAGE_CLOUD_BINDING, val)
        .await
}

pub(crate) async fn save_persisted_binding(
    host: &ScopedHostApi,
    binding: &CloudBinding,
    device_name: &str,
) -> RuntimeResult<()> {
    host.secret_set("default", SECRET_CLOUD_AUTH_TOKEN, &binding.token)
        .await
        .map_err(|_| RuntimeError::Other("cloud credential storage unavailable".into()))?;
    save_persisted_binding_metadata(host, binding, device_name).await
}

/// Older signed installations could save a binding but lose their device ID
/// during activation. Only recover the ID from the same cloud and account.
pub(crate) async fn previous_device_id(host: &ScopedHostApi) -> RuntimeResult<Option<String>> {
    let Some(raw) = host.storage_get("default", STORAGE_CLOUD_BINDING).await? else {
        return Ok(None);
    };
    let invalid = || RuntimeError::Other("invalid stored device identity".into());
    let binding: PersistedCloudBinding = serde_json::from_value(raw).map_err(|_| invalid())?;
    let (url, _, tenant, user, id): (String, serde_json::Value, String, String, String) =
        serde_json::from_str(&binding.scope).map_err(|_| invalid())?;
    if url != binding.cloud_url
        || tenant.is_empty()
        || Some(tenant) != binding.tenant_id
        || user.is_empty()
        || user != binding.user_id
        || !id.strip_prefix("dev-").is_some_and(|suffix| {
            suffix.len() == 12 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
        })
    {
        return Err(invalid());
    }
    Ok(Some(id))
}

pub(crate) async fn load_persisted_binding(host: &ScopedHostApi) -> Option<(CloudBinding, String)> {
    let raw = host
        .storage_get("default", STORAGE_CLOUD_BINDING)
        .await
        .ok()??;
    let persisted: PersistedCloudBinding = serde_json::from_value(raw).ok()?;
    let token = host
        .secret_get("default", SECRET_CLOUD_AUTH_TOKEN)
        .await
        .ok()??;
    let trimmed = token.trim();
    if trimmed.is_empty() || persisted.cloud_url.trim().is_empty() {
        return None;
    }
    let device_name = persisted.device_name.clone();
    Some((persisted.into_binding(trimmed.to_string()), device_name))
}

pub(crate) async fn delete_persisted_binding(host: &ScopedHostApi) {
    let _ = host.storage_delete("default", STORAGE_CLOUD_BINDING).await;
    let _ = host.secret_delete("default", SECRET_CLOUD_AUTH_TOKEN).await;
}

fn perm_matches(granted: &str, requested: &str) -> bool {
    if granted == "*" || granted == requested {
        return true;
    }
    if let Some(prefix) = granted.strip_suffix('*') {
        return requested.starts_with(prefix);
    }
    false
}

/// Construct a strictly least-privilege [`PrincipalContext`] for inbound Cloud-to-Device
/// task execution (`TaskDispatch`, `TaskSteer`, `TaskCancel`, `TaskApprovalResolve`).
///
/// Security invariants:
/// - `auth_method == "device_tunnel"` (NEVER `"local_ipc"` / `local_desktop`)
/// - `role` is strictly attenuated to `"member"` or `"viewer"` (NEVER `superadmin`/`owner`/`admin`)
/// - `permissions` are strictly intersected with [`ALLOWED_INBOUND_PERMS`] (NEVER `"*"` or `host:*`)
pub(crate) fn build_inbound_execution_principal(
    binding: Option<&CloudBinding>,
) -> PrincipalContext {
    let (tenant_id, user_id, email, owner_role, owner_perms) = match binding {
        Some(b) => (
            b.owner.0.clone(),
            b.owner.1.clone(),
            b.user_email.clone().unwrap_or_default(),
            b.owner_role.as_str(),
            &b.owner_permissions,
        ),
        None => (
            "default".to_string(),
            "device-tunnel".to_string(),
            String::new(),
            "member",
            const { &BTreeSet::new() },
        ),
    };
    let role = if owner_role.eq_ignore_ascii_case("viewer") {
        "viewer".to_string()
    } else {
        "member".to_string()
    };
    let permissions: BTreeSet<String> = ALLOWED_INBOUND_PERMS
        .iter()
        .filter(|perm| owner_perms.is_empty() || owner_perms.iter().any(|g| perm_matches(g, perm)))
        .map(|s| (*s).to_string())
        .collect();
    let principal = PrincipalContext {
        tenant_id,
        user_id,
        email,
        role,
        permissions,
        auth_method: "device_tunnel".to_string(),
    };
    debug_assert!(!principal.is_platform_superadmin());
    debug_assert!(!principal.permissions.contains("*"));
    principal
}

/// Build the effective [`NetGuardPolicy`] for all outbound Cloud-Edge HTTP and WebSocket calls.
/// Always blocks cloud metadata/special IPs, HTTP redirects, and system proxies.
pub(crate) fn build_net_guard_policy(
    test_override: Option<&NetGuardPolicy>,
    timeout: Duration,
) -> NetGuardPolicy {
    test_override
        .cloned()
        .unwrap_or_else(NetGuardPolicy::global)
        .with_allow_special_ips(false)
        .with_follow_redirects(false)
        .with_allow_system_proxy(false)
        .with_connect_timeout(CLOUD_CONNECT_TIMEOUT)
        .with_timeout(timeout)
        .with_max_response_bytes(MAX_CLOUD_JSON_BYTES)
}

pub(crate) fn map_net_guard_err(err: NetGuardError) -> RuntimeError {
    RuntimeError::Other(err.to_string())
}

pub(crate) async fn prepare_cloud_http(
    url: &str,
    test_override: Option<&NetGuardPolicy>,
    timeout: Duration,
) -> RuntimeResult<(reqwest::Client, Url)> {
    let policy = build_net_guard_policy(test_override, timeout);
    ValidatedHttpClient::new(policy)
        .prepare_url(url)
        .await
        .map_err(map_net_guard_err)
}

pub(crate) fn to_ws_base(http_url: &str) -> String {
    if let Some(rest) = http_url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = http_url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        http_url.to_string()
    }
}

pub(crate) fn endpoint(raw: &str) -> RuntimeResult<String> {
    let invalid = || RuntimeError::Other("invalid cloud URL".into());
    let url = reqwest::Url::parse(raw.trim()).map_err(|_| invalid())?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(url.scheme() == "https" || (local && url.scheme() == "http"))
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

pub(crate) fn looks_like_session_jwt(token: &str) -> bool {
    if token.starts_with("as_sk_") || token.starts_with("as_dev_") {
        return false;
    }
    let parts: Vec<&str> = token.split('.').collect();
    (parts.len() == 2 || parts.len() == 3)
        && parts.iter().all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
}

const TARGETS_CATEGORY: &str = "edge.target.v1";
const STORAGE_SESSION_TARGETS_PREFIX: &str = "session_targets/";

pub(crate) async fn load_session_target(
    host: &ScopedHostApi,
    shared_targets: bool,
    tenant_id: &str,
    session_id: &str,
    journal: Option<&agistack_plugin_sdk::native::journal::ScopedJournal>,
) -> RuntimeResult<agistack_cloud_edge_contracts::ExecutionTarget> {
    use agistack_cloud_edge_contracts::ExecutionTarget;
    use agistack_plugin_sdk::native::journal::JournalQuery;

    if shared_targets {
        let j =
            journal.ok_or_else(|| RuntimeError::Other("execution target unavailable".into()))?;
        let p = j.bound_principal()?;
        if tenant_id != p.tenant_id || session_id.is_empty() {
            return Err(RuntimeError::Other(
                "execution target scope mismatch".into(),
            ));
        }
        let query = JournalQuery {
            category: TARGETS_CATEGORY.into(),
            channel: session_id.into(),
            through: i64::MAX,
            reverse: true,
            limit: 1,
            ..Default::default()
        };
        if let Some(row) = j.page(tenant_id, &p.user_id, query).await?.first() {
            return serde_json::from_str(&row.body)
                .map_err(|_| RuntimeError::Other("invalid execution target".into()));
        }
    }
    // Desktop and pre-journal installations keep their original local targets.
    let key = format!("{STORAGE_SESSION_TARGETS_PREFIX}{session_id}");
    match host.storage_get(tenant_id, &key).await? {
        Some(value) => serde_json::from_value(value)
            .map_err(|_| RuntimeError::Other("invalid execution target".into())),
        None => Ok(ExecutionTarget::Local),
    }
}

pub(crate) async fn save_session_target(
    host: &ScopedHostApi,
    shared_targets: bool,
    tenant_id: &str,
    session_id: &str,
    target: agistack_cloud_edge_contracts::ExecutionTarget,
    journal: RuntimeResult<agistack_plugin_sdk::native::journal::ScopedJournal>,
) -> RuntimeResult<agistack_cloud_edge_contracts::ExecutionTarget> {
    use agistack_plugin_sdk::native::journal::{JournalBatch, JournalEntry};

    if shared_targets {
        let j = journal?;
        let p = j.bound_principal()?;
        if tenant_id != p.tenant_id || session_id.is_empty() {
            return Err(RuntimeError::Other(
                "execution target scope mismatch".into(),
            ));
        }
        for _ in 0..16 {
            let (rev, body) = j
                .load(tenant_id, &p.user_id)
                .await?
                .unwrap_or((0, "{}".into()));
            let batch = JournalBatch {
                expected_revision: rev,
                body,
                append: vec![JournalEntry {
                    category: TARGETS_CATEGORY.into(),
                    channel: session_id.into(),
                    item: String::new(),
                    seq: rev
                        .checked_add(1)
                        .ok_or_else(|| RuntimeError::Other("journal revision exhausted".into()))?,
                    body: serde_json::json!(target).to_string(),
                }],
                ..Default::default()
            };
            if j.compare_and_append(tenant_id, &p.user_id, batch).await? {
                return Ok(target);
            }
        }
        return Err(RuntimeError::Other("execution target busy".into()));
    }

    let key = format!("{STORAGE_SESSION_TARGETS_PREFIX}{session_id}");
    host.storage_set(tenant_id, &key, serde_json::json!(target))
        .await?;
    Ok(target)
}
