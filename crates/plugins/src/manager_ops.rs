//! Inspection, market search, compatibility exemptions, log queries, and
//! runtime diagnostics routines for [`PluginManager`].

use std::collections::BTreeMap;

use agistack_runtime::{FiberState, PluginManifestV2};
use chrono::Utc;
use serde_json::json;

use crate::agipkg;
use crate::builtin_catalog::find_curated_plugin;
use crate::diagnostics::{check_dir_writable, IndexHealthCheck, PluginDiagnosticsReport};
use crate::fiber_bridge::PluginInspectResult;
use crate::lifecycle::install::{
    read_local_archive_bounded, resolve_local_source, LocalPluginSource, TempDirCleanup,
};
use crate::log_store::{PluginLogEntry, PluginLogQuery};
use crate::manager::PluginManager;
use crate::manifest::{
    current_host_platform, parse_manifest_value, CompatibilityExemption,
    AGISTACK_PLUGIN_API_VERSION,
};
use crate::market::{
    read_package_readme, MarketIndexConfig, MarketIndexKind, MarketSearchQuery,
    MarketSearchResponse, MarketVersionEntry, LOCAL_INDEX_ID, LOCAL_SPEC_PREFIX,
};
use crate::task_queue::package_step;

impl PluginManager {
    /// Both preview and execution must use the selected archive, even when a
    /// package with the same ID and version is already mounted.
    pub(crate) async fn stage_local_market(
        &self,
        spec: &str,
        dest: &std::path::Path,
    ) -> Result<(), String> {
        if self.external_plugins_disabled() {
            return Err("external plugins disabled".into());
        }
        let bytes = self.market.read_local_package(spec).await?;
        let target = dest.to_owned();
        tokio::task::spawn_blocking(move || agipkg::extract(&bytes, &target, true))
            .await
            .map_err(|_| "local market archive extraction failed")?
    }

    pub async fn inspect_spec(&self, spec: &str) -> Result<PluginInspectResult, String> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return Err("plugin spec must not be empty".into());
        }

        if trimmed.starts_with(LOCAL_SPEC_PREFIX) {
            let dir = self
                .profile_dir
                .join("staging")
                .join(format!("inspect-{}", uuid::Uuid::new_v4().simple()));
            let _guard = TempDirCleanup::new(dir.clone());
            self.stage_local_market(trimmed, &dir).await?;
            return self.inspect_directory(&dir, None, None).await;
        }

        // 1. Check installed disk package by ID.
        if let Some(pkg) = self.disk_package_for(trimmed) {
            return self.inspect_directory(&pkg.dir, Some(&pkg), None).await;
        }

        // 2. Check packaged native_module factory by ID.
        let source_id = self.instance_package(trimmed);
        if let Some(factory) = self
            .native_factories
            .read()
            .ok()
            .and_then(|g| g.get(source_id.as_deref().unwrap_or(trimmed)).cloned())
        {
            let manifest = factory.manifest();
            return Ok(self.inspect_from_manifest(
                &manifest,
                factory.readme_markdown(),
                Ok(()),
                true,
                Some(manifest.version.clone()),
            ));
        }

        // 3. Check local filesystem path (`file:/path`, existing directory, or local archive).
        if let Some(local_src) = resolve_local_source(trimmed)? {
            match local_src {
                LocalPluginSource::Directory(local_path) => {
                    return self.inspect_directory(&local_path, None, None).await;
                }
                LocalPluginSource::Archive(archive_path) => {
                    let inspect_dir = self
                        .profile_dir
                        .join("staging")
                        .join(format!("inspect-{}", uuid::Uuid::new_v4().simple()));
                    let _inspect_guard = TempDirCleanup::new(inspect_dir.clone());
                    let path_for_read = archive_path.clone();
                    let target_for_extract = inspect_dir.clone();
                    tokio::task::spawn_blocking(move || {
                        let bytes = read_local_archive_bounded(&path_for_read)?;
                        agipkg::extract(
                            &bytes,
                            &target_for_extract,
                            agipkg::is_package(&path_for_read.to_string_lossy()),
                        )
                    })
                    .await
                    .map_err(|e| format!("local archive inspect task failed: {e}"))??;
                    return self.inspect_directory(&inspect_dir, None, None).await;
                }
            }
        }

        // 4. Resolve remote market release first (matching install precedence so preflight
        // inspection reviews the exact version, manifest, and signature that install fetches).
        let host_snapshot = self.host_capabilities_snapshot();
        if let Some(remote) = self
            .market
            .resolve_remote_download_for_host(trimmed, None, Some(&host_snapshot))
            .await?
        {
            return self.inspect_remote(&remote, false).await;
        }

        // 5. Fall back to official built-in curated catalog when no remote release is available.
        if let Some(curated) = find_curated_plugin(trimmed) {
            let manifest = parse_manifest_value(curated.manifest_json)?;
            let inst_v = self.manifest_for(&manifest.id).map(|m| m.version);
            return Ok(self.inspect_from_manifest(
                &manifest,
                Some(curated.readme_markdown),
                Ok(()),
                inst_v.is_some(),
                inst_v,
            ));
        }
        Err("plugin or package path not found".into())
    }

    pub(crate) async fn inspect_remote(
        &self,
        remote: &crate::ResolvedRemotePackage,
        batch: bool,
    ) -> Result<PluginInspectResult, String> {
        let bytes = match batch.then(|| self.reviewed_archives.take(remote)).flatten() {
            Some(bytes) => bytes,
            None => {
                crate::download_remote_archive(&remote.url, remote.expected_sha256.as_deref())
                    .await?
            }
        };
        let dir = self
            .profile_dir
            .join("staging")
            .join(format!("inspect-{}", uuid::Uuid::new_v4().simple()));
        let dest = dir.clone();
        let portable = remote.requires_portable_package();
        let (bytes, _guard) = tokio::task::spawn_blocking(move || {
            // Extraction outlives a cancelled preview. Keep cleanup with the
            // writer until it has finished, then transfer it to the reader.
            let guard = TempDirCleanup::new(dest.clone());
            agipkg::extract(&bytes, &dest, portable)?;
            Ok::<_, String>((bytes, guard))
        })
        .await
        .map_err(|_| "archive inspection failed")??;
        let report = self.inspect_directory(&dir, None, Some(remote)).await?;
        if batch && report.update_review.is_some() {
            self.reviewed_archives.remember(remote, bytes);
        }
        Ok(report)
    }

    pub(crate) async fn inspect_directory(
        &self,
        dir: &std::path::Path,
        installed: Option<&crate::fiber_bridge::InstalledPackageState>,
        remote: Option<&crate::ResolvedRemotePackage>,
    ) -> Result<PluginInspectResult, String> {
        let (manifest, trust) = package_step(|| self.read_candidate(dir))?;
        if installed.is_some_and(|old| old.manifest != manifest) {
            return Err("installed package manifest changed".into());
        }
        trust.check_binding(&manifest, remote)?;
        let entry_check = self
            .inspect_entries(dir, &manifest, !trust.portable && remote.is_none())
            .await;
        package_step(|| {
            let version = self.update_manifest(&manifest.id).map(|m| m.version);
            let readme = installed
                .map(|old| old.readme.clone())
                .unwrap_or_else(|| read_package_readme(dir));
            let mut result = self.inspect_from_manifest(
                &manifest,
                readme,
                entry_check,
                version.is_some(),
                version,
            );
            result.requires_publisher_trust = self.requires_publisher_trust(&trust, remote);
            let binding = trust.binding(dir)?;
            if result.installed && result.entries_valid {
                result.update_review = self.update_review(&manifest, &trust, &binding).ok();
                result.ui_module_migration = self.ui_module_migration(&manifest, &trust, &binding);
                result.session_document_migration =
                    self.session_document_migration(&manifest, &trust, &binding);
            }
            result.package_sha256 = Some(binding);
            result.signer_key_id = trust.signer_key_id;
            result.trusted = trust.trusted;
            Ok(result)
        })
    }

    fn inspect_from_manifest(
        &self,
        manifest: &PluginManifestV2,
        readme_markdown: Option<String>,
        entry_check: Result<(), String>,
        installed: bool,
        installed_version: Option<String>,
    ) -> PluginInspectResult {
        let (added_permissions, removed_permissions) = if installed {
            if let Some(current) = self.update_manifest(&manifest.id) {
                let cur_set: std::collections::BTreeSet<&str> = current
                    .permissions
                    .required
                    .iter()
                    .map(String::as_str)
                    .collect();
                let next_set: std::collections::BTreeSet<&str> = manifest
                    .permissions
                    .required
                    .iter()
                    .map(String::as_str)
                    .collect();
                let added = next_set
                    .difference(&cur_set)
                    .map(|s| (*s).to_owned())
                    .collect();
                let removed = cur_set
                    .difference(&next_set)
                    .map(|s| (*s).to_owned())
                    .collect();
                (added, removed)
            } else {
                (Vec::new(), Vec::new())
            }
        } else {
            (Vec::new(), Vec::new())
        };
        PluginInspectResult {
            update_review: None,
            session_document_migration: None,
            ui_module_migration: None,
            trusted: false,
            requires_publisher_trust: false,
            signer_key_id: None,
            package_sha256: None,
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            description: manifest.description.clone(),
            kind: manifest.runtime.kind,
            author: manifest.author.clone(),
            category: manifest.category.clone(),
            engine_range: manifest.compatibility.host_api.clone(),
            platforms: manifest.compatibility.platforms.clone(),
            provides: manifest.provides.clone(),
            dependencies: manifest.required_dependency_targets(),
            permissions_required: manifest.permissions.required.clone(),
            permissions_optional: manifest.permissions.optional.clone(),
            declared_permissions: manifest.permissions.declares.clone(),
            declared_tools: manifest
                .runtime
                .tools
                .iter()
                .map(|t| t.name.clone())
                .collect(),
            declared_routes: manifest.routes.clone(),
            declared_ui_views: manifest.ui.views.clone(),
            declared_ui_slots: manifest.ui.slots.clone(),
            has_skills: manifest.assets.skills_dir.is_some(),
            has_workflows: manifest.assets.workflows_dir.is_some(),
            has_rules: manifest.assets.rules_dir.is_some(),
            has_ui_assets: manifest.assets.ui_dir.is_some(),
            entries_valid: entry_check.is_ok(),
            entry_error: entry_check.err(),
            compatibility: self.evaluate_manifest_compat(manifest),
            installed,
            installed_version,
            added_permissions,
            removed_permissions,
            readme_markdown,
            config_schema: manifest.settings.schema.clone(),
        }
    }

    /// Build the authoritative [`agistack_runtime::HostCapabilitiesSnapshot`]
    /// for this running Host profile, platform target, and registered service
    /// contract revisions.
    pub fn host_capabilities_snapshot(&self) -> agistack_runtime::HostCapabilitiesSnapshot {
        let mut capabilities = Vec::new();
        if crate::plugin_host_executable().is_ok() {
            capabilities.push("execution:process".to_owned());
        }
        self.kernel.capabilities_snapshot(
            env!("CARGO_PKG_VERSION"),
            AGISTACK_PLUGIN_API_VERSION,
            crate::compat_resolver::current_host_os_arch(),
            capabilities,
        )
    }

    pub async fn search_market(&self, query: &MarketSearchQuery) -> MarketSearchResponse {
        let mut installed: BTreeMap<String, String> = self
            .packages
            .read()
            .map(|g| {
                g.iter()
                    .map(|(k, v)| (k.clone(), v.manifest.version.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let skipped: Vec<_> = self
            .ledger
            .read()
            .map(|ledger| {
                ledger
                    .packages
                    .keys()
                    .filter(|id| !installed.contains_key(*id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        package_step(|| {
            for id in skipped {
                if let Some((old, _)) = self.skipped_guest(&id) {
                    installed.insert(id, old.version);
                }
            }
        });
        let compat = self
            .compatibility
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let host_snapshot = self.host_capabilities_snapshot();
        self.market
            .search_with_host(query, &installed, &compat, Some(&host_snapshot), "stable")
            .await
    }

    pub async fn market_versions(
        &self,
        plugin_id: &str,
    ) -> Result<Vec<MarketVersionEntry>, String> {
        let host_snapshot = self.host_capabilities_snapshot();
        self.market
            .versions_for_with_host(plugin_id, Some(&host_snapshot), "stable")
            .await
    }

    pub fn list_indexes(&self) -> Vec<MarketIndexConfig> {
        self.market.list_indexes()
    }

    pub fn replace_indexes(
        &self,
        next: Vec<MarketIndexConfig>,
    ) -> Result<Vec<MarketIndexConfig>, String> {
        let saved = self.market.replace_indexes(next)?;
        self.logs.record(
            "info",
            "market",
            None,
            None,
            format!("Updated market indexes ({} configured)", saved.len()),
            json!({}),
        );
        Ok(saved)
    }

    pub async fn refresh_indexes(
        &self,
        index_id: Option<&str>,
    ) -> Vec<crate::market::MarketIndexRefreshResult> {
        let results = self.market.refresh_indexes(index_id).await;
        let ok_count = results.iter().filter(|r| r.ok).count();
        self.logs.record(
            "info",
            "market",
            None,
            None,
            format!(
                "Refreshed market indexes ({ok_count}/{} succeeded)",
                results.len()
            ),
            json!({ "index_id": index_id }),
        );
        results
    }

    pub fn list_trusted_publishers(&self) -> Result<Vec<agipkg::TrustedPublisherEntry>, String> {
        agipkg::TrustedPublisherStore::for_profile(&self.profile_dir).list()
    }

    pub fn add_trusted_publisher(
        &self,
        public_key_ed25519: &str,
        label: Option<String>,
    ) -> Result<agipkg::TrustedPublisherEntry, String> {
        let entry = agipkg::TrustedPublisherStore::for_profile(&self.profile_dir)
            .add(public_key_ed25519, label)?;
        self.artifact_cache.bump_trust_store_generation();
        self.logs.record(
            "info",
            "publishers",
            None,
            None,
            format!("Added trusted publisher '{}'", entry.key_id),
            json!({ "key_id": entry.key_id, "label": entry.label }),
        );
        Ok(entry)
    }

    pub fn remove_trusted_publisher(&self, key_id: &str) -> Result<bool, String> {
        let removed =
            agipkg::TrustedPublisherStore::for_profile(&self.profile_dir).remove(key_id)?;
        if removed {
            self.artifact_cache.bump_trust_store_generation();
            self.logs.record(
                "warn",
                "publishers",
                None,
                None,
                format!("Removed trusted publisher '{key_id}'"),
                json!({ "key_id": key_id }),
            );
        }
        Ok(removed)
    }

    /// Check all disk-installed packages against enabled market indexes and return
    /// every plugin that has a newer SemVer release available.
    pub async fn check_updates(
        &self,
        force_refresh: bool,
    ) -> Result<Vec<crate::fiber_bridge::PluginUpdateCandidate>, String> {
        let resp = self
            .search_market(&MarketSearchQuery {
                installed_only: true,
                updates_only: true,
                force_refresh,
                page: 1,
                page_size: 100,
                ..Default::default()
            })
            .await;

        let ledger = self
            .ledger
            .read()
            .ok()
            .map(|g| g.clone())
            .unwrap_or_default();
        let mut out = Vec::new();
        for item in resp.items {
            if ledger
                .packages
                .get(&item.id)
                .is_some_and(|r| r.source.strip_prefix("market:") == Some(LOCAL_INDEX_ID))
            {
                // Explicit local builds never follow a same-name remote release.
                continue;
            }
            let Some(current_version) = item.installed_version.clone() else {
                continue;
            };
            let is_major_update = match (
                crate::manifest::SemVer::parse(&item.version),
                crate::manifest::SemVer::parse(&current_version),
            ) {
                (Ok(latest), Ok(cur)) => latest.major > cur.major,
                _ => false,
            };
            let latest_entry = item
                .versions
                .iter()
                .find(|v| v.version == item.version)
                .or_else(|| item.versions.first());
            let signer_key_id = latest_entry.and_then(|v| v.signer_key_id.clone());
            let installed_signer = ledger
                .packages
                .get(&item.id)
                .and_then(|r| r.package_trust.as_ref())
                .and_then(|t| t.signer_key_id.clone());
            let signer_matches_installed = match (&installed_signer, &signer_key_id) {
                (Some(prev), Some(next)) => prev == next,
                (None, _) => true,
                (Some(_), None) => false,
            };
            let source = ledger
                .packages
                .get(&item.id)
                .map(|r| r.source.clone())
                .unwrap_or_else(|| format!("market:{}", item.index_id));
            let compatibility = item.compatibility.unwrap_or_else(|| {
                self.compatibility
                    .read()
                    .map(|c| {
                        c.evaluate_for_profile(
                            &item.id,
                            &item.version,
                            item.engine_range.as_deref(),
                            &item.platforms,
                            Some(&self.profile_name),
                        )
                    })
                    .unwrap_or_else(|_| {
                        crate::manifest::CompatibilityStore::default().evaluate_for_profile(
                            &item.id,
                            &item.version,
                            item.engine_range.as_deref(),
                            &item.platforms,
                            Some(&self.profile_name),
                        )
                    })
            });
            let resolution = item.resolution.as_ref();
            let requires_client_upgrade = !item.update_available
                && resolution.is_some_and(|r| {
                    r.status
                        == crate::compat_resolver::MarketResolutionStatus::UpdateRequiresUpgrade
                });
            // Do not emit upgrade-only entries until API DTO serialization exposes
            // `requires_client_upgrade` and `upgrade_version` (PR-C3).
            if requires_client_upgrade {
                continue;
            }
            let upgrade_version =
                resolution.and_then(|r| r.latest_visible_requires_upgrade_version.clone());
            let min_host_version = resolution.and_then(|r| r.min_host_version.clone());
            let min_client_version = resolution.and_then(|r| r.min_client_version.clone());
            let missing_contracts = resolution
                .map(|r| r.missing_contracts.clone())
                .unwrap_or_default();
            out.push(crate::fiber_bridge::PluginUpdateCandidate {
                plugin_id: item.id,
                name: item.name,
                current_version,
                latest_version: item.version,
                index_id: item.index_id,
                source,
                is_major_update,
                signer_key_id,
                signer_matches_installed,
                compatibility,
                available_versions: item.versions.into_iter().map(|v| v.version).collect(),
                requires_client_upgrade,
                upgrade_version,
                min_host_version,
                min_client_version,
                missing_contracts,
            });
        }
        // Keep updates supplied by healthy indexes, but never report an
        // incomplete empty result as confirmation that everything is current.
        if out.is_empty() {
            if let Some(warning) = resp.warnings.into_iter().next() {
                return Err(warning);
            }
        }
        Ok(out)
    }

    pub fn list_exemptions(&self) -> Vec<CompatibilityExemption> {
        self.compatibility
            .read()
            .map(|g| g.exemptions.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn set_exemption(
        &self,
        plugin_id: &str,
        allowed_version: &str,
        accept_risk: bool,
        reason: &str,
    ) -> Result<CompatibilityExemption, String> {
        if !accept_risk {
            return Err(
                "granting a compatibility exemption strictly requires accept_risk=true".into(),
            );
        }
        let version = allowed_version.trim();
        if version.is_empty() || version == "*" {
            return Err("compatibility exemption must specify an exact plugin version (wildcards are forbidden)".into());
        }
        let ex = CompatibilityExemption {
            plugin_id: plugin_id.to_string(),
            allowed_version: version.to_string(),
            host_api_version: AGISTACK_PLUGIN_API_VERSION.to_string(),
            reason: if reason.trim().is_empty() {
                "operator accepted compatibility risk".to_string()
            } else {
                reason.trim().to_string()
            },
            granted_at_ms: Utc::now().timestamp_millis(),
        };
        if let Ok(mut guard) = self.compatibility.write() {
            guard.exemptions.insert(plugin_id.to_string(), ex.clone());
            guard.save(&self.compat_path)?;
        }
        self.logs.record(
            "warn",
            "compatibility",
            Some(plugin_id),
            None,
            format!(
                "Granted risk exemption for '{plugin_id}' v{allowed_version}: {}",
                ex.reason
            ),
            json!({ "allowed_version": allowed_version }),
        );
        Ok(ex)
    }

    pub fn revoke_exemption(&self, plugin_id: &str) -> Result<bool, String> {
        let removed = if let Ok(mut guard) = self.compatibility.write() {
            let existed = guard.exemptions.remove(plugin_id).is_some();
            if existed {
                guard.save(&self.compat_path)?;
            }
            existed
        } else {
            false
        };
        if removed {
            self.logs.record(
                "info",
                "compatibility",
                Some(plugin_id),
                None,
                format!("Revoked compatibility exemption for '{plugin_id}'"),
                json!({}),
            );
        }
        Ok(removed)
    }

    pub fn query_logs(&self, q: &PluginLogQuery) -> Vec<PluginLogEntry> {
        self.logs.query(q)
    }

    pub fn clear_logs(&self) -> Result<(), String> {
        self.logs.clear();
        Ok(())
    }

    pub async fn diagnostics(&self) -> PluginDiagnosticsReport {
        let fibers = self.kernel.context().list_fibers();
        let active_fibers_count = fibers
            .iter()
            .filter(|f| f.state == FiberState::Active)
            .count();
        let active_capabilities_count = self.kernel.context().active_capabilities().len();
        let installed_packages_count = self.packages.read().map(|g| g.len()).unwrap_or(0);
        let profile_dir_writable = check_dir_writable(&self.profile_dir);

        let all_indexes = self.market.list_indexes();
        let enabled_indexes_count = all_indexes.iter().filter(|i| i.enabled).count();
        let mut index_checks = Vec::new();
        for idx in all_indexes {
            if !idx.enabled {
                continue;
            }
            match idx.kind {
                MarketIndexKind::LocalDir => {
                    let ok = self.market.local_dir_ready();
                    index_checks.push(IndexHealthCheck {
                        id: idx.id,
                        name: idx.name,
                        url: idx.url,
                        enabled: idx.enabled,
                        ok,
                        message: if ok {
                            "local market directory ready"
                        } else {
                            "local market directory unavailable"
                        }
                        .into(),
                    });
                }
                MarketIndexKind::Builtin => index_checks.push(IndexHealthCheck {
                    id: idx.id,
                    name: idx.name,
                    url: idx.url,
                    enabled: idx.enabled,
                    ok: true,
                    message: "embedded curated catalog ready".into(),
                }),
                MarketIndexKind::DshV1 | MarketIndexKind::DshHubApi => {
                    let policy = agistack_net_guard::NetGuardPolicy::global_for(
                        agistack_net_guard::NetworkPurpose::Market,
                    )
                    .with_timeout(std::time::Duration::from_secs(4))
                    .with_connect_timeout(std::time::Duration::from_secs(4))
                    .with_max_response_bytes(64 * 1024)
                    .with_user_agent(format!("agistack-plugins/{}", env!("CARGO_PKG_VERSION")));
                    let guard = agistack_net_guard::ValidatedHttpClient::new(policy);
                    let (ok, message) = match guard.prepare_url(&idx.url).await {
                        Ok((client, url)) => match client.get(url).send().await {
                            Ok(resp) if resp.status().is_success() => {
                                (true, format!("HTTP {}", resp.status().as_u16()))
                            }
                            Ok(resp) => (false, format!("HTTP {}", resp.status().as_u16())),
                            Err(_) => (false, crate::market::errors::unavailable(&idx.url)),
                        },
                        Err(err) => (false, crate::market::errors::guard(&idx.url, err)),
                    };
                    index_checks.push(IndexHealthCheck {
                        id: idx.id,
                        name: idx.name,
                        url: idx.url,
                        enabled: idx.enabled,
                        ok,
                        message,
                    });
                }
            }
        }

        PluginDiagnosticsReport {
            profile: self.profile_name.clone(),
            host_api_version: AGISTACK_PLUGIN_API_VERSION.to_string(),
            platform: current_host_platform().to_string(),
            profile_dir: self.profile_dir.to_string_lossy().to_string(),
            profile_dir_writable,
            wasm_ptc_ready: true,
            active_fibers_count,
            active_capabilities_count,
            installed_packages_count,
            enabled_indexes_count,
            pending_restarts: self.pending_restarts(),
            index_checks,
        }
    }
}

#[cfg(test)]
#[path = "manager_ops_tests.rs"]
mod tests;
