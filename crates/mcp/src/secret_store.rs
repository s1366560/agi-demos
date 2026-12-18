//! Vault-backed MCP secret persistence, deterministic vault-safe key encoding,
//! legacy plaintext migration, and atomic `0o600` config file I/O.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::protocol::{McpError, McpServerConfig, McpTransportConfig};

const MAX_MCP_SECRET_KEY_LEN: usize = 400;
static ATOMIC_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Scoped secret persistence port consumed by [`crate::McpManager`].
#[async_trait]
pub trait McpSecretStore: Send + Sync {
    async fn get_secret(&self, key: &str) -> Result<Option<String>, McpError>;
    async fn set_secret(&self, key: &str, value: &str) -> Result<(), McpError>;
    async fn delete_secret(&self, key: &str) -> Result<bool, McpError>;
}

/// In-memory [`McpSecretStore`] enforcing the exact same key and non-empty value
/// constraints as `ApplicationCredentialVault`.
#[derive(Default)]
pub struct InMemoryMcpSecretStore {
    entries: RwLock<BTreeMap<String, String>>,
}

impl InMemoryMcpSecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> BTreeMap<String, String> {
        self.entries.read().map(|g| g.clone()).unwrap_or_default()
    }
}

#[async_trait]
impl McpSecretStore for InMemoryMcpSecretStore {
    async fn get_secret(&self, key: &str) -> Result<Option<String>, McpError> {
        validate_mcp_secret_key(key)?;
        Ok(self
            .entries
            .read()
            .map_err(|_| McpError::SecretStore("in-memory secret store poisoned".into()))?
            .get(key)
            .cloned())
    }

    async fn set_secret(&self, key: &str, value: &str) -> Result<(), McpError> {
        validate_mcp_secret_key(key)?;
        if value.is_empty() {
            return Err(McpError::SecretStore(
                "vault secret value must not be empty".into(),
            ));
        }
        self.entries
            .write()
            .map_err(|_| McpError::SecretStore("in-memory secret store poisoned".into()))?
            .insert(key.to_string(), value.to_string());
        Ok(())
    }

    async fn delete_secret(&self, key: &str) -> Result<bool, McpError> {
        validate_mcp_secret_key(key)?;
        Ok(self
            .entries
            .write()
            .map_err(|_| McpError::SecretStore("in-memory secret store poisoned".into()))?
            .remove(key)
            .is_some())
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_encode(&digest)
}

/// Deterministic, injective (for inputs <= 64 bytes), vault-safe key segment encoder.
///
/// Guarantees zero `:`, `/`, `..`, leading/trailing `.`, or control characters, and keeps
/// every resulting scoped vault key strictly well below the 512-byte vault cap.
pub fn encode_key_segment(raw: &str) -> String {
    if !raw.is_empty()
        && raw.len() <= 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        raw.to_string()
    } else if raw.len() <= 64 {
        format!("~x_{}", hex_encode(raw.as_bytes()))
    } else {
        format!("~h_{}", sha256_hex(raw.as_bytes()))
    }
}

pub fn bearer_token_key(server_name: &str) -> String {
    format!("mcp.{}.bearer_token", encode_key_segment(server_name))
}

pub fn env_key(server_name: &str, env_name: &str) -> String {
    format!(
        "mcp.{}.env.{}",
        encode_key_segment(server_name),
        encode_key_segment(env_name)
    )
}

pub fn header_key(server_name: &str, header_name: &str) -> String {
    format!(
        "mcp.{}.header.{}",
        encode_key_segment(server_name),
        encode_key_segment(header_name)
    )
}

/// Validate a vault secret key before reading, writing, or deleting it.
pub fn validate_mcp_secret_key(key: &str) -> Result<(), McpError> {
    if key.is_empty() || key.len() > MAX_MCP_SECRET_KEY_LEN {
        return Err(McpError::SecretStore(format!(
            "invalid MCP secret key length ({} bytes)",
            key.len()
        )));
    }
    let Some(rest) = key.strip_prefix("mcp.") else {
        return Err(McpError::SecretStore(format!(
            "MCP secret key '{key}' must start with 'mcp.'"
        )));
    };
    if rest.is_empty()
        || key.ends_with('.')
        || key.contains(':')
        || key.contains("..")
        || key.contains('/')
        || key.chars().any(char::is_control)
    {
        return Err(McpError::SecretStore(format!(
            "MCP secret key '{key}' contains disallowed characters"
        )));
    }
    Ok(())
}

/// Serialize-only persisted MCP transport descriptor (contains ZERO plaintext secret fields).
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum PersistedMcpTransportConfig {
    Stdio {
        command: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env_secret_keys: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        empty_env_keys: BTreeSet<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    StreamableHttp {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bearer_token_secret_key: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        header_secret_keys: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        empty_header_keys: BTreeSet<String>,
    },
    WebSocket {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bearer_token_secret_key: Option<String>,
    },
}

/// Serialize-only persisted MCP server configuration written to `mcp_servers.json`.
#[derive(Debug, Clone, Serialize)]
pub struct PersistedMcpServerConfig {
    pub name: String,
    pub transport: PersistedMcpTransportConfig,
    pub call_timeout_ms: u64,
    pub enabled: bool,
}

impl PersistedMcpServerConfig {
    /// Collect every vault secret key referenced by this persisted server entry.
    pub fn secret_keys(&self) -> BTreeSet<String> {
        let mut keys = BTreeSet::new();
        match &self.transport {
            PersistedMcpTransportConfig::Stdio {
                env_secret_keys, ..
            } => {
                keys.extend(env_secret_keys.values().cloned());
            }
            PersistedMcpTransportConfig::StreamableHttp {
                bearer_token_secret_key,
                header_secret_keys,
                ..
            } => {
                if let Some(k) = bearer_token_secret_key {
                    keys.insert(k.clone());
                }
                keys.extend(header_secret_keys.values().cloned());
            }
            PersistedMcpTransportConfig::WebSocket {
                bearer_token_secret_key,
                ..
            } => {
                if let Some(k) = bearer_token_secret_key {
                    keys.insert(k.clone());
                }
            }
        }
        keys
    }

    /// Build a secret-free [`McpServerConfig`] safe for summaries and inspection endpoints.
    pub fn redacted_config(&self) -> McpServerConfig {
        let transport = match &self.transport {
            PersistedMcpTransportConfig::Stdio {
                command, args, cwd, ..
            } => McpTransportConfig::Stdio {
                command: command.clone(),
                args: args.clone(),
                env: BTreeMap::new(),
                cwd: cwd.clone(),
            },
            PersistedMcpTransportConfig::StreamableHttp { url, .. } => {
                McpTransportConfig::StreamableHttp {
                    url: url.clone(),
                    bearer_token: None,
                    headers: BTreeMap::new(),
                }
            }
            PersistedMcpTransportConfig::WebSocket { url, .. } => McpTransportConfig::WebSocket {
                url: url.clone(),
                bearer_token: None,
            },
        };
        McpServerConfig {
            name: self.name.clone(),
            transport,
            call_timeout_ms: self.call_timeout_ms,
            enabled: self.enabled,
        }
    }
}

/// Deserialize-only transport schema accepting BOTH scrubbed vault-key references
/// and legacy plaintext fields for transparent on-boot migration.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum DiskMcpTransportConfig {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env_secret_keys: BTreeMap<String, String>,
        #[serde(default)]
        empty_env_keys: BTreeSet<String>,
        #[serde(default)]
        env: Option<BTreeMap<String, String>>,
        #[serde(default)]
        cwd: Option<String>,
    },
    StreamableHttp {
        url: String,
        #[serde(default)]
        bearer_token_secret_key: Option<String>,
        #[serde(default)]
        header_secret_keys: BTreeMap<String, String>,
        #[serde(default)]
        empty_header_keys: BTreeSet<String>,
        #[serde(default)]
        bearer_token: Option<String>,
        #[serde(default)]
        headers: Option<BTreeMap<String, String>>,
    },
    WebSocket {
        url: String,
        #[serde(default)]
        bearer_token_secret_key: Option<String>,
        #[serde(default)]
        bearer_token: Option<String>,
    },
}

/// Deserialize-only on-disk entry supporting both scrubbed and legacy plaintext formats.
#[derive(Debug, Clone, Deserialize)]
pub struct DiskMcpServerConfig {
    pub name: String,
    pub transport: DiskMcpTransportConfig,
    #[serde(default = "default_call_timeout_ms")]
    pub call_timeout_ms: u64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_call_timeout_ms() -> u64 {
    30_000
}

fn default_enabled() -> bool {
    true
}

fn validate_owned_key(key: &str, expected: String) -> Result<(), McpError> {
    validate_mcp_secret_key(key)?;
    if key != expected {
        return Err(McpError::SecretStore(
            "MCP credential belongs to another setting".into(),
        ));
    }
    Ok(())
}

/// Convert a runtime [`McpServerConfig`] into its scrubbed [`PersistedMcpServerConfig`]
/// plus the list of `(vault_key, secret_value)` pairs that must be stored in the vault.
pub fn plan_scrubbed_config(
    config: &McpServerConfig,
) -> Result<(PersistedMcpServerConfig, Vec<(String, String)>), McpError> {
    let mut secrets = Vec::new();
    let transport = match &config.transport {
        McpTransportConfig::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            let mut env_secret_keys = BTreeMap::new();
            let mut empty_env_keys = BTreeSet::new();
            for (k, v) in env {
                if v.is_empty() {
                    empty_env_keys.insert(k.clone());
                } else {
                    let sk = env_key(&config.name, k);
                    validate_mcp_secret_key(&sk)?;
                    env_secret_keys.insert(k.clone(), sk.clone());
                    secrets.push((sk, v.clone()));
                }
            }
            PersistedMcpTransportConfig::Stdio {
                command: command.clone(),
                args: args.clone(),
                env_secret_keys,
                empty_env_keys,
                cwd: cwd.clone(),
            }
        }
        McpTransportConfig::StreamableHttp {
            url,
            bearer_token,
            headers,
        } => {
            let bearer_token_secret_key = match bearer_token.as_deref() {
                Some(tok) if !tok.is_empty() => {
                    let sk = bearer_token_key(&config.name);
                    validate_mcp_secret_key(&sk)?;
                    secrets.push((sk.clone(), tok.to_string()));
                    Some(sk)
                }
                _ => None,
            };
            let mut header_secret_keys = BTreeMap::new();
            let mut empty_header_keys = BTreeSet::new();
            for (k, v) in headers {
                if v.is_empty() {
                    empty_header_keys.insert(k.clone());
                } else {
                    let sk = header_key(&config.name, k);
                    validate_mcp_secret_key(&sk)?;
                    header_secret_keys.insert(k.clone(), sk.clone());
                    secrets.push((sk, v.clone()));
                }
            }
            PersistedMcpTransportConfig::StreamableHttp {
                url: url.clone(),
                bearer_token_secret_key,
                header_secret_keys,
                empty_header_keys,
            }
        }
        McpTransportConfig::WebSocket { url, bearer_token } => {
            let bearer_token_secret_key = match bearer_token.as_deref() {
                Some(tok) if !tok.is_empty() => {
                    let sk = bearer_token_key(&config.name);
                    validate_mcp_secret_key(&sk)?;
                    secrets.push((sk.clone(), tok.to_string()));
                    Some(sk)
                }
                _ => None,
            };
            PersistedMcpTransportConfig::WebSocket {
                url: url.clone(),
                bearer_token_secret_key,
            }
        }
    };

    Ok((
        PersistedMcpServerConfig {
            name: config.name.clone(),
            transport,
            call_timeout_ms: config.call_timeout_ms,
            enabled: config.enabled,
        },
        secrets,
    ))
}

/// Migrate a deserialized disk entry into a scrubbed [`PersistedMcpServerConfig`],
/// writing any legacy plaintext secret values into `store`.
///
/// Returns `(persisted, migrated)` where `migrated` is `true` if any legacy plaintext
/// fields were present and need to be scrubbed from disk.
pub async fn migrate_disk_entry(
    entry: DiskMcpServerConfig,
    store: Option<&dyn McpSecretStore>,
) -> Result<(PersistedMcpServerConfig, bool), McpError> {
    let name = entry.name;
    let mut legacy_secrets: Vec<(String, String)> = Vec::new();
    let mut had_legacy_fields = false;

    let transport = match entry.transport {
        DiskMcpTransportConfig::Stdio {
            command,
            args,
            mut env_secret_keys,
            mut empty_env_keys,
            env,
            cwd,
        } => {
            for (var, sk) in &env_secret_keys {
                validate_owned_key(sk, env_key(&name, var))?;
            }
            if let Some(legacy_env) = env {
                had_legacy_fields = true;
                for (k, v) in legacy_env {
                    if v.is_empty() {
                        empty_env_keys.insert(k);
                    } else {
                        let sk = env_key(&name, &k);
                        validate_mcp_secret_key(&sk)?;
                        empty_env_keys.remove(&k);
                        env_secret_keys.insert(k, sk.clone());
                        legacy_secrets.push((sk, v));
                    }
                }
            }
            PersistedMcpTransportConfig::Stdio {
                command,
                args,
                env_secret_keys,
                empty_env_keys,
                cwd,
            }
        }
        DiskMcpTransportConfig::StreamableHttp {
            url,
            mut bearer_token_secret_key,
            mut header_secret_keys,
            mut empty_header_keys,
            bearer_token,
            headers,
        } => {
            if let Some(sk) = bearer_token_secret_key.as_deref() {
                validate_owned_key(sk, bearer_token_key(&name))?;
            }
            for (header, sk) in &header_secret_keys {
                validate_owned_key(sk, header_key(&name, header))?;
            }
            if let Some(tok) = bearer_token {
                had_legacy_fields = true;
                if !tok.is_empty() {
                    let sk = bearer_token_key(&name);
                    validate_mcp_secret_key(&sk)?;
                    bearer_token_secret_key = Some(sk.clone());
                    legacy_secrets.push((sk, tok));
                }
            }
            if let Some(legacy_headers) = headers {
                had_legacy_fields = true;
                for (k, v) in legacy_headers {
                    if v.is_empty() {
                        empty_header_keys.insert(k);
                    } else {
                        let sk = header_key(&name, &k);
                        validate_mcp_secret_key(&sk)?;
                        empty_header_keys.remove(&k);
                        header_secret_keys.insert(k, sk.clone());
                        legacy_secrets.push((sk, v));
                    }
                }
            }
            PersistedMcpTransportConfig::StreamableHttp {
                url,
                bearer_token_secret_key,
                header_secret_keys,
                empty_header_keys,
            }
        }
        DiskMcpTransportConfig::WebSocket {
            url,
            mut bearer_token_secret_key,
            bearer_token,
        } => {
            if let Some(sk) = bearer_token_secret_key.as_deref() {
                validate_owned_key(sk, bearer_token_key(&name))?;
            }
            if let Some(tok) = bearer_token {
                had_legacy_fields = true;
                if !tok.is_empty() {
                    let sk = bearer_token_key(&name);
                    validate_mcp_secret_key(&sk)?;
                    bearer_token_secret_key = Some(sk.clone());
                    legacy_secrets.push((sk, tok));
                }
            }
            PersistedMcpTransportConfig::WebSocket {
                url,
                bearer_token_secret_key,
            }
        }
    };

    if !legacy_secrets.is_empty() {
        let Some(secret_store) = store else {
            return Err(McpError::SecretStore(format!(
                "cannot migrate plaintext MCP secrets for server '{name}' without an attached secret store"
            )));
        };
        let mut written: Vec<String> = Vec::new();
        for (k, v) in &legacy_secrets {
            if let Err(err) = secret_store.set_secret(k, v).await {
                for prev in &written {
                    let _ = secret_store.delete_secret(prev).await;
                }
                return Err(err);
            }
            written.push(k.clone());
        }
    }

    Ok((
        PersistedMcpServerConfig {
            name,
            transport,
            call_timeout_ms: entry.call_timeout_ms,
            enabled: entry.enabled,
        },
        had_legacy_fields,
    ))
}

async fn fetch_required_secret(
    server_name: &str,
    key: &str,
    store: Option<&dyn McpSecretStore>,
) -> Result<String, McpError> {
    validate_mcp_secret_key(key)?;
    let Some(secret_store) = store else {
        return Err(McpError::SecretStore(format!(
            "secret store unavailable while loading secret '{key}' for MCP server '{server_name}'"
        )));
    };
    match secret_store.get_secret(key).await? {
        Some(val) => Ok(val),
        None => Err(McpError::SecretStore(format!(
            "missing vaulted secret '{key}' for MCP server '{server_name}'"
        ))),
    }
}

/// Hydrate a scrubbed [`PersistedMcpServerConfig`] into a live [`McpServerConfig`] by
/// reading every referenced secret key from `store` (failing closed if missing or denied).
pub async fn hydrate_persisted_config(
    persisted: &PersistedMcpServerConfig,
    store: Option<&dyn McpSecretStore>,
) -> Result<McpServerConfig, McpError> {
    let transport = match &persisted.transport {
        PersistedMcpTransportConfig::Stdio {
            command,
            args,
            env_secret_keys,
            empty_env_keys,
            cwd,
        } => {
            let mut env = BTreeMap::new();
            for k in empty_env_keys {
                env.insert(k.clone(), String::new());
            }
            for (var, sk) in env_secret_keys {
                let val = fetch_required_secret(&persisted.name, sk, store).await?;
                env.insert(var.clone(), val);
            }
            McpTransportConfig::Stdio {
                command: command.clone(),
                args: args.clone(),
                env,
                cwd: cwd.clone(),
            }
        }
        PersistedMcpTransportConfig::StreamableHttp {
            url,
            bearer_token_secret_key,
            header_secret_keys,
            empty_header_keys,
        } => {
            let bearer_token = match bearer_token_secret_key.as_deref() {
                Some(sk) => Some(fetch_required_secret(&persisted.name, sk, store).await?),
                None => None,
            };
            let mut headers = BTreeMap::new();
            for k in empty_header_keys {
                headers.insert(k.clone(), String::new());
            }
            for (hdr, sk) in header_secret_keys {
                let val = fetch_required_secret(&persisted.name, sk, store).await?;
                headers.insert(hdr.clone(), val);
            }
            McpTransportConfig::StreamableHttp {
                url: url.clone(),
                bearer_token,
                headers,
            }
        }
        PersistedMcpTransportConfig::WebSocket {
            url,
            bearer_token_secret_key,
        } => {
            let bearer_token = match bearer_token_secret_key.as_deref() {
                Some(sk) => Some(fetch_required_secret(&persisted.name, sk, store).await?),
                None => None,
            };
            McpTransportConfig::WebSocket {
                url: url.clone(),
                bearer_token,
            }
        }
    };

    Ok(McpServerConfig {
        name: persisted.name.clone(),
        transport,
        call_timeout_ms: persisted.call_timeout_ms,
        enabled: persisted.enabled,
    })
}

/// Atomically write `contents` to `path` with strict Unix `0o600` owner-only permissions,
/// `sync_all`, and same-directory `rename`.
pub fn write_private_atomic(path: &Path, contents: &[u8]) -> Result<(), McpError> {
    use std::io::Write;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("mcp_servers.json");
    let pid = std::process::id();
    let seq = ATOMIC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{pid}.{seq}"));

    let write_res = (|| -> Result<(), McpError> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(contents)?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        drop(file);
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res
}

#[cfg(test)]
#[path = "secret_store_tests.rs"]
mod tests;
