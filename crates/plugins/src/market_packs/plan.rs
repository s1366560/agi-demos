use std::collections::VecDeque;

use agistack_runtime::{is_valid_plugin_id, PluginManifestV2};

use super::candidates::{Candidate, Source, Sources};
use super::*;

pub(super) struct Resolved {
    pub plan: InstallPlan,
    pub sources: BTreeMap<String, Source>,
}

pub(crate) fn provides(m: &PluginManifestV2, target: &str) -> bool {
    if is_valid_plugin_id(target) {
        return m.id == target;
    }
    m.provides.iter().any(|p| p == target)
        || target
            .strip_prefix("event:")
            .is_some_and(|topic| m.events.handles.iter().any(|h| h.topic == topic))
}

fn roots(specs: &[String]) -> VecDeque<String> {
    let mut roots = VecDeque::new();
    for spec in specs {
        let spec = spec.trim();
        let name = spec.strip_prefix("pack:").unwrap_or(spec);
        if let Some(pack) = OFFICIAL_PACKS.iter().find(|pack| pack.id == name) {
            roots.extend(pack.plugins.iter().map(|id| id.to_string()));
        } else {
            roots.push_back(spec.to_owned());
        }
    }
    roots
}

impl PluginManager {
    pub(super) async fn prepare_market_batch(&self, specs: &[String]) -> Result<Resolved, String> {
        let mut sources = Sources::new(self);
        let mut known = self
            .all_known_manifests()
            .into_iter()
            .map(|(id, m, _)| (id, m))
            .collect::<BTreeMap<_, _>>();
        for m in self.kernel.active_manifests() {
            known.insert(m.id.clone(), m);
        }
        let contracts = self.kernel.guest_service_contracts();
        let mut selected = BTreeMap::<String, Candidate>::new();
        let mut owners = BTreeMap::<String, String>::new();
        let mut unresolved = BTreeSet::new();
        let mut queue = roots(specs);
        let mut attempted = BTreeSet::new();
        let mut order = Vec::new();
        while let Some(target) = queue.pop_front() {
            if owners.contains_key(&target) || unresolved.contains(&target) {
                continue;
            }
            let id = if is_valid_plugin_id(&target) && !target.ends_with(".agipkg") {
                target.clone()
            } else if target.starts_with("capability:")
                || target.starts_with("tool:")
                || target.starts_with("event:")
            {
                let mut providers = known
                    .values()
                    .filter(|m| provides(m, &target))
                    .map(|m| m.id.clone())
                    .collect::<BTreeSet<_>>();
                if providers.is_empty() {
                    providers.extend(
                        contracts
                            .iter()
                            .chain(sources.seed_contracts().await)
                            .chain(selected.values().map(|c| &c.manifest))
                            .filter(|m| provides(m, &target))
                            .map(|m| m.id.clone()),
                    );
                }
                if providers.len() != 1 {
                    unresolved.insert(target);
                    continue;
                }
                providers.pop_first().expect("one provider")
            } else {
                unresolved.insert(target);
                continue;
            };
            if attempted.insert(id.clone()) {
                let candidate = if let Some(manifest) = known.get(&id) {
                    let official = self
                        .ledger
                        .read()
                        .ok()
                        .and_then(|ledger| ledger.packages.get(&id)?.package_trust.clone())
                        .is_some_and(|trust| {
                            trust.curated
                                || trust.trusted
                                    && trust
                                        .signer_key_id
                                        .is_some_and(|key| official_key_id().as_ref() == Ok(&key))
                        });
                    if !self.runtime().plugin_registry().is_active(&id) {
                        unresolved.insert(id.clone());
                    }
                    Candidate {
                        manifest: manifest.clone(),
                        source: None,
                        official,
                    }
                } else {
                    let candidate = match sources.inspect(&id).await {
                        Ok(candidate) => candidate,
                        Err(e) if crate::market::errors::is_network(&e) => return Err(e),
                        Err(_) => {
                            unresolved.insert(id);
                            continue;
                        }
                    };
                    queue.extend(candidate.manifest.required_dependency_targets());
                    candidate
                };
                order.push(id.clone());
                selected.insert(id.clone(), candidate);
            }
            if selected
                .get(&id)
                .is_some_and(|c| provides(&c.manifest, &target))
            {
                owners.insert(target, id);
            } else {
                unresolved.insert(target);
            }
        }
        let mut required_by = BTreeMap::<String, BTreeSet<String>>::new();
        let mut edges = BTreeMap::<String, BTreeSet<String>>::new();
        let mut advertised = BTreeSet::new();
        for (id, candidate) in &selected {
            if candidate.source.is_none() {
                continue;
            }
            for capability in &candidate.manifest.provides {
                if !advertised.insert(capability) || self.kernel.is_dependency_satisfied(capability)
                {
                    unresolved.insert(capability.clone());
                }
            }
            for dependency in candidate
                .manifest
                .dependencies
                .iter()
                .filter(|d| !d.optional)
            {
                let Some(owner) = owners.get(&dependency.target) else {
                    continue;
                };
                if dependency.version_range.as_ref().is_some_and(|range| {
                    !crate::semver_matches_range(&selected[owner].manifest.version, range)
                        .unwrap_or(false)
                }) {
                    unresolved.insert(dependency.target.clone());
                }
                required_by
                    .entry(owner.clone())
                    .or_default()
                    .insert(id.clone());
                edges.entry(id.clone()).or_default().insert(owner.clone());
            }
        }
        let mut steps = Vec::new();
        let mut sources = BTreeMap::new();
        while !order.is_empty() {
            let Some(i) = order.iter().position(|id| {
                edges
                    .get(id)
                    .is_none_or(|deps| deps.iter().all(|d| !selected.contains_key(d)))
            }) else {
                unresolved.extend(order);
                break;
            };
            let id = order.remove(i);
            let candidate = selected.remove(&id).expect("selected candidate");
            let m = candidate.manifest;
            steps.push(InstallPlanStep {
                plugin_id: id.clone(),
                name: m.name,
                version: m.version,
                runtime_kind: m.runtime.kind.as_str().to_owned(),
                already_installed: candidate.source.is_none(),
                required_by: required_by
                    .remove(&id)
                    .unwrap_or_default()
                    .into_iter()
                    .collect(),
                permissions: m.permissions.required,
                permissions_optional: m.permissions.optional,
                official: candidate.official,
            });
            if let Some(source) = candidate.source {
                sources.insert(id, source);
            }
        }
        let mut plan = InstallPlan {
            plan_sha256: String::new(),
            requested: specs.to_owned(),
            steps,
            to_install_count: if unresolved.is_empty() {
                sources.len()
            } else {
                0
            },
            unresolved: unresolved.into_iter().collect(),
        };
        let bindings: Vec<_> = sources
            .iter()
            .map(|(id, source)| {
                (
                    id,
                    &source.spec,
                    &source.binding,
                    source.remote.as_ref().map(|r| (&r.url, &r.expected_sha256)),
                )
            })
            .collect();
        plan.plan_sha256 = crate::market_download::sha256_hex(
            &serde_json::to_vec(&(&plan, bindings)).expect("serializable install plan"),
        );
        Ok(Resolved { plan, sources })
    }
}
