//! Filesystem scanning, resource listing, workspace upsert, and DTO mappers for `SkillCatalog`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agistack_skill_core::{
    is_valid_skill_name, parse_skill_markdown, parse_skill_markdown_with_fallback,
    SkillInvocationPolicy, SkillResourceBase, SkillSummary as CoreSkillSummary,
};
use agistack_skills_rules_contracts::{
    SkillInvocationPolicyDto, SkillResourceBaseDto, SkillSummaryDto,
};

use crate::catalog::{ScanReport, MAX_SKILL_BYTES};
use crate::skills::{ConfiguredRoot, LoadedSkill, SkillOrigin};

pub(crate) fn is_workspace_scope(scope: &str) -> bool {
    scope == "workspace" || scope.starts_with("workspace:")
}

pub(crate) fn policy_to_dto(p: SkillInvocationPolicy) -> SkillInvocationPolicyDto {
    SkillInvocationPolicyDto {
        model_invocable: p.model_invocable,
        user_invocable: p.user_invocable,
    }
}

fn base_to_dto(base: Option<&SkillResourceBase>) -> Option<SkillResourceBaseDto> {
    match base {
        None => None,
        Some(SkillResourceBase::Directory { path, host }) => {
            Some(SkillResourceBaseDto::Directory {
                path: path.clone(),
                host: host.clone(),
            })
        }
        Some(SkillResourceBase::Url { url }) => {
            Some(SkillResourceBaseDto::Url { url: url.clone() })
        }
        Some(SkillResourceBase::Opaque { description }) => Some(SkillResourceBaseDto::Opaque {
            description: description.clone(),
        }),
    }
}

pub(crate) fn summary_from_core(s: &CoreSkillSummary, enabled: bool) -> SkillSummaryDto {
    SkillSummaryDto {
        name: s.name.clone(),
        description: s.description.clone(),
        source_scope: s.source.clone(),
        enabled,
        allowed_tools: s.allowed_tools.clone(),
        resources: s.resources.clone(),
        invocation: policy_to_dto(s.invocation),
        when_to_use: s.when_to_use.clone(),
        provider: Some(s.provider.clone()),
        path: s.path.clone(),
        resource_base: base_to_dto(s.resource_base.as_ref()),
        version: s.version.clone(),
    }
}

pub(crate) fn scan_dir_into(
    cfg: &ConfiguredRoot,
    provider_order: usize,
    target: &mut BTreeMap<String, LoadedSkill>,
    scan: &mut ScanReport,
    bundles_only: bool,
) {
    if cfg.dir.is_symlink() {
        return;
    }
    let Ok(canonical) = cfg.dir.canonicalize() else {
        return;
    };
    if let Some(boundary) = &cfg.workspace_boundary {
        if boundary
            .canonicalize()
            .ok()
            .is_none_or(|base| !canonical.starts_with(base))
        {
            return;
        }
    }
    let Ok(rd) = std::fs::read_dir(&canonical) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();

    for (local_order, path) in entries.into_iter().enumerate() {
        if path.is_symlink() {
            continue;
        }
        if path.is_dir() {
            scan_bundle_dir(cfg, provider_order, local_order, path, target, scan);
        } else if !bundles_only
            && path.is_file()
            && path
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            scan_flat_md(cfg, provider_order, local_order, path, target, scan);
        }
    }
}

fn scan_bundle_dir(
    cfg: &ConfiguredRoot,
    provider_order: usize,
    local_order: usize,
    path: PathBuf,
    target: &mut BTreeMap<String, LoadedSkill>,
    scan: &mut ScanReport,
) {
    let Some(dir_name) = path.file_name().and_then(|s| s.to_str()) else {
        return;
    };
    if cfg.skip_system && dir_name == ".system" {
        return;
    }
    let skill_file = path.join("SKILL.md");
    if !skill_file.is_file() || skill_file.is_symlink() {
        return;
    }
    let Some(raw) = scan.read(&skill_file, MAX_SKILL_BYTES, false) else {
        return;
    };
    match parse_skill_markdown_with_fallback(&raw, Some(dir_name)) {
        Ok(parsed) => {
            if target.contains_key(&parsed.name) {
                return;
            }
            let base = Some(SkillResourceBase::Directory {
                path: path.to_string_lossy().into_owned(),
                host: None,
            });
            let summary = SkillSummaryDto {
                name: parsed.name.clone(),
                description: parsed.description,
                source_scope: cfg.scope.clone(),
                enabled: true,
                allowed_tools: parsed.allowed_tools,
                resources: parsed.resources,
                invocation: policy_to_dto(parsed.invocation),
                when_to_use: parsed.when_to_use,
                provider: Some(cfg.scope.clone()),
                path: Some(skill_file.to_string_lossy().into_owned()),
                resource_base: base_to_dto(base.as_ref()),
                version: parsed.version,
            };
            target.insert(
                summary.name.clone(),
                LoadedSkill {
                    summary,
                    rank: cfg.rank,
                    provider_order,
                    local_order,
                    origin: SkillOrigin::LocalFile {
                        source_file: skill_file,
                        root_dir: Some(path),
                        editable: cfg.editable,
                    },
                    raw_markdown: raw,
                    base,
                    invocation: parsed.invocation,
                },
            );
        }
        Err(_) => {
            scan.invalid_frontmatter += 1;
        }
    }
}

fn scan_flat_md(
    cfg: &ConfiguredRoot,
    provider_order: usize,
    local_order: usize,
    path: PathBuf,
    target: &mut BTreeMap<String, LoadedSkill>,
    scan: &mut ScanReport,
) {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return;
    };
    if stem.eq_ignore_ascii_case("readme") || stem.eq_ignore_ascii_case("skill") {
        return;
    }
    if !is_valid_skill_name(stem) {
        return;
    }
    let Some(raw) = scan.read(&path, MAX_SKILL_BYTES, false) else {
        return;
    };
    match parse_skill_markdown_with_fallback(&raw, Some(stem)) {
        Ok(parsed) => {
            if target.contains_key(&parsed.name) {
                return;
            }
            let summary = SkillSummaryDto {
                name: parsed.name.clone(),
                description: parsed.description,
                source_scope: cfg.scope.clone(),
                enabled: true,
                allowed_tools: parsed.allowed_tools,
                resources: parsed.resources,
                invocation: policy_to_dto(parsed.invocation),
                when_to_use: parsed.when_to_use,
                provider: Some(cfg.scope.clone()),
                path: Some(path.to_string_lossy().into_owned()),
                resource_base: None,
                version: parsed.version,
            };
            target.insert(
                summary.name.clone(),
                LoadedSkill {
                    summary,
                    rank: cfg.rank,
                    provider_order,
                    local_order,
                    origin: SkillOrigin::LocalFile {
                        source_file: path,
                        root_dir: None,
                        editable: cfg.editable,
                    },
                    raw_markdown: raw,
                    base: None,
                    invocation: parsed.invocation,
                },
            );
        }
        Err(_) => {
            scan.invalid_frontmatter += 1;
        }
    }
}

pub(crate) fn collect_bundled_resources(root: &Path, current: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_symlink() {
            continue;
        }
        if path.is_dir() {
            collect_bundled_resources(root, &path, out);
        } else if path.is_file() && path.file_name().and_then(|s| s.to_str()) != Some("SKILL.md") {
            if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

/// Create or update a local workspace skill under `<workspace_root>/.agents/skills/<name>/SKILL.md`.
pub(crate) fn upsert_workspace_skill(
    workspace_root: &Path,
    name: &str,
    raw_content: &str,
) -> Result<PathBuf, (u16, String)> {
    if !is_valid_skill_name(name) {
        return Err((
            400,
            format!("invalid skill name '{name}': must be kebab-case ^[a-z0-9]+(?:-[a-z0-9]+)*$"),
        ));
    }
    if raw_content.len() > MAX_SKILL_BYTES {
        return Err((400, "skill content exceeds the 256 KiB limit".into()));
    }
    let parsed = parse_skill_markdown(raw_content)
        .map_err(|e| (400, format!("invalid SKILL.md frontmatter: {e}")))?;
    if parsed.name != name {
        return Err((
            400,
            format!(
                "frontmatter name '{}' does not match requested skill name '{name}'",
                parsed.name
            ),
        ));
    }
    let canon_ws = workspace_root
        .canonicalize()
        .map_err(|e| (400, format!("workspace root unavailable: {e}")))?;
    let skills_base = canon_ws.join(".agents").join("skills");
    if skills_base.is_symlink() {
        return Err((403, "workspace skills root cannot be a symlink".into()));
    }
    std::fs::create_dir_all(&skills_base)
        .map_err(|e| (500, format!("create skills directory: {e}")))?;
    let canon_base = skills_base
        .canonicalize()
        .map_err(|e| (500, format!("canonicalize skills directory: {e}")))?;
    if !canon_base.starts_with(&canon_ws) {
        return Err((
            403,
            "workspace skills directory escapes workspace root".into(),
        ));
    }
    let skill_dir = canon_base.join(name);
    if skill_dir.is_symlink() {
        return Err((403, "skill directory cannot be a symlink".into()));
    }
    std::fs::create_dir_all(&skill_dir)
        .map_err(|e| (500, format!("create skill directory: {e}")))?;
    let target = skill_dir.join("SKILL.md");
    if target.is_symlink() {
        return Err((403, "SKILL.md cannot be a symlink".into()));
    }
    let tmp = skill_dir.join(format!(".SKILL.md.tmp.{}", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, raw_content)
        .map_err(|e| (500, format!("write temporary skill file: {e}")))?;
    std::fs::rename(&tmp, &target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        (500, format!("commit skill file: {e}"))
    })?;
    Ok(target)
}
