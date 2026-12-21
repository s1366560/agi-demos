use super::*;
use agistack_dev_workspace_contracts::WorkspaceUpdate;

struct NoWorkspace;

#[async_trait]
impl WorkspaceAccess for NoWorkspace {
    async fn subscribe(&self, _: &ScopedHostApi, _: WorkspaceUpdate) -> RuntimeResult<()> {
        unreachable!()
    }
    async fn session_roots(
        &self,
        _: &ScopedHostApi,
        _: Vec<PathBuf>,
        _: &PrincipalContext,
        _: &str,
        _: bool,
    ) -> Result<Vec<PathBuf>, PluginHttpResponse> {
        unreachable!()
    }
    fn validated_folders(&self, _: &[String]) -> Result<Vec<PathBuf>, (u16, String)> {
        unreachable!()
    }
}

#[test]
fn first_parallel_release_keeps_only_the_original_guest_grants() {
    let factory = SkillsRulesFactory::new(PathBuf::new(), Arc::new(NoWorkspace));
    assert!(factory.legacy_guest_contract("desktop", "0.3.5").is_none());
    let single = factory.legacy_guest_contract("desktop", "0.3.4").unwrap();
    single.validate().unwrap();
    assert!(!legacy::enabled(&single).unwrap());
    assert!(single.ui.settings_view.is_none());
    assert!(!single.permissions.required.iter().any(|p| p == "ui:view"));
    assert!(single.events.publishes.iter().all(|e| !e.client_visible));
    assert_eq!(single.permissions.required.len(), 30);
    for version in ["0.3.0", "0.3.1", "0.3.2", "0.3.3"] {
        let manifest = factory
            .legacy_guest_contract("desktop", version)
            .expect("two-tool release");
        assert_eq!(manifest.version, version);
        assert!(legacy::enabled(&manifest).unwrap());
        assert!(manifest.ui.settings_view.is_none());
    }
    assert!(factory.legacy_guest_contract("cloud", "0.2.0").is_none());
    let old = factory
        .legacy_guest_contract("desktop", "0.3.0")
        .expect("first parallel release");
    assert_eq!(old.version, "0.3.0");
    assert!(old.runtime.parallel);
    old.validate().unwrap();
    assert_eq!(
        old.provides
            .iter()
            .filter(|s| s.starts_with("tool:"))
            .collect::<Vec<_>>(),
        ["tool:load_skill", "tool:read_skill_resource"]
    );
    assert_eq!(old.routes.len(), 4);
    assert!(old
        .routes
        .iter()
        .all(|r| !(r.method == "POST" && r.path == "/skills"
            || r.method == "GET" && r.path == "/skills/{name}")));
    assert!(old.events.publishes.is_empty());
    assert_eq!(old.events.intercepts.len(), 2);
    assert_eq!(old.permissions.required.len(), 22);
    for grant in [
        "event:intercept:agent.pre_step",
        "event:handle:tools.invoke.skill",
        "event:handle:skills.register_provider",
        "event:handle:skills.register_runtime",
    ] {
        assert!(!old.permissions.required.iter().any(|g| g == grant));
    }
}

#[test]
fn legacy_guest_rejects_serial_relabelled_and_mixed_grants() {
    let old = legacy::contract("0.3.0").unwrap();
    assert!(legacy::enabled(&old).unwrap());
    assert!(!legacy::enabled(&crate::manifest()).unwrap());
    let mut serial = old.clone();
    serial.runtime.parallel = false;
    assert!(legacy::enabled(&serial).is_err());
    let mut relabelled = old.clone();
    relabelled.version = "0.3.4".into();
    assert!(legacy::enabled(&relabelled).is_err());
    let mut mixed = old.clone();
    mixed
        .permissions
        .required
        .push("event:intercept:agent.pre_step".into());
    assert!(legacy::enabled(&mixed).is_err());
    let mut incomplete = old.clone();
    incomplete
        .permissions
        .required
        .retain(|c| c != "event:handle:tools.invoke.load_skill");
    assert!(legacy::enabled(&incomplete).is_err());
    let mut newer_routes = old;
    newer_routes.routes = crate::manifest().routes;
    assert!(legacy::enabled(&newer_routes).is_err());
}

#[test]
fn legacy_tools_only_see_enabled_original_bundles_and_scoped_resources() {
    use std::{collections::BTreeMap, fs};
    let root = std::env::temp_dir().join(format!("skills-legacy-{}", uuid::Uuid::new_v4()));
    let bundle = root.join(".agents/skills/guide");
    for (dir, text) in [
        (&bundle, "Original"),
        (&root.join(".agistack/skills/guide"), "New workspace"),
        (&root.join("user/guide"), "User"),
    ] {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: guide\ndescription: Read guide\n---\n{text}"),
        )
        .unwrap();
    }
    fs::write(
        root.join(".agents/skills/extra.md"),
        "---\nname: extra\ndescription: Flat skill\n---\nExtra",
    )
    .unwrap();
    fs::write(bundle.join("note.txt"), "Published resource").unwrap();
    fs::write(root.join("outside.txt"), "Private").unwrap();
    let catalog = SkillCatalog::discover(&root, Some(&root.join("user")));
    let roots = std::slice::from_ref(&root);
    let old = catalog.legacy_view(roots, vec![], &BTreeMap::new(), false);
    assert_eq!(old.list().len(), 1);
    assert_eq!(
        old.load_fresh_definition("guide", true, false)
            .unwrap()
            .content,
        "Original"
    );
    assert!(catalog
        .legacy_view(&[], vec![], &BTreeMap::new(), true)
        .list()
        .is_empty());
    let disabled = catalog.legacy_view(
        roots,
        vec![],
        &BTreeMap::from([("guide".to_owned(), false)]),
        false,
    );
    assert!(disabled
        .load_fresh_definition("guide", true, false)
        .is_err());
    let base = bundle.canonicalize().unwrap();
    assert_eq!(
        legacy::resource(&base, "note.txt").unwrap(),
        "Published resource"
    );
    assert!(legacy::resource(&base, "../../../outside.txt").is_err());
    assert!(legacy::resource(&base, root.join("outside.txt").to_str().unwrap()).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("outside.txt"), bundle.join("alias")).unwrap();
        assert!(legacy::resource(&base, "alias").is_err());
    }
    fs::remove_dir_all(root).unwrap();
}
