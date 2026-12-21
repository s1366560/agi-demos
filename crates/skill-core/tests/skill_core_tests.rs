use agistack_plugin_abi::ScopePath;
use agistack_skill_core::{
    catalog_description, digest_catalog_entries, extract_slash_skill_gestures,
    is_potential_skill_rel_path, is_usable_on_host, is_valid_skill_name, parse_skill_markdown,
    parse_skill_markdown_with_fallback, ranks, render_catalog_initial, render_catalog_update,
    render_skill_content, FrontmatterError, LayerCollectionInput, SkillCandidate,
    SkillCatalogEntry, SkillErrorCode, SkillInvocationPolicy, SkillLookupOptions,
    SkillRegistration, SkillRegistryState, SkillResourceBase, SkillSummary, RUNTIME_PROVIDER_NAME,
};
use serde_json::json;

fn summary(
    name: &str,
    desc: &str,
    source: &str,
    provider: &str,
    resource_base: Option<SkillResourceBase>,
) -> SkillSummary {
    SkillSummary {
        name: name.into(),
        description: desc.into(),
        when_to_use: None,
        invocation: SkillInvocationPolicy::default(),
        source: source.into(),
        provider: provider.into(),
        enabled: true,
        path: None,
        resource_base,
        allowed_tools: vec![],
        resources: vec![],
        version: None,
    }
}

#[test]
fn skill_name_grammar_is_strict_kebab_case() {
    assert!(is_valid_skill_name("rust-perf"));
    assert!(is_valid_skill_name("a"));
    assert!(is_valid_skill_name("office-2026-v2"));
    assert!(!is_valid_skill_name(""));
    assert!(!is_valid_skill_name("Rust-Perf"));
    assert!(!is_valid_skill_name("rust_perf"));
    assert!(!is_valid_skill_name("-leading"));
    assert!(!is_valid_skill_name("trailing-"));
    assert!(!is_valid_skill_name("double--dash"));
    assert!(!is_valid_skill_name("has space"));
    assert!(!is_valid_skill_name("../escape"));
}

#[test]
fn frontmatter_parses_v2_fields_and_rejects_legacy_camel_case_keys() {
    let md = concat!(
        "\u{feff}---\r\n",
        "name: rust-perf\r\n",
        "description: Profile Rust crates cleanly\r\n",
        "when-to-use: Latency profiling\r\n",
        "disable-model-invocation: true\r\n",
        "user-invocable: yes\r\n",
        "allowed-tools:\r\n",
        "  - read\r\n",
        "  - grep\r\n",
        "version: \"1.2.0\"\r\n",
        "metadata:\r\n",
        "  owner: perf\r\n",
        "---\r\n",
        "# Rust Perf\r\n",
        "Measure first.\r\n",
    );

    let parsed = parse_skill_markdown(md).expect("valid frontmatter");
    assert_eq!(parsed.name, "rust-perf");
    assert_eq!(parsed.description, "Profile Rust crates cleanly");
    assert_eq!(parsed.when_to_use.as_deref(), Some("Latency profiling"));
    assert_eq!(
        parsed.invocation,
        SkillInvocationPolicy {
            model_invocable: false,
            user_invocable: true,
        }
    );
    assert_eq!(parsed.allowed_tools, vec!["read", "grep"]);
    assert_eq!(parsed.version.as_deref(), Some("1.2.0"));
    assert_eq!(
        parsed.metadata.as_ref().and_then(|m| m.get("owner")),
        Some(&json!("perf"))
    );
    assert_eq!(parsed.content, "# Rust Perf\r\nMeasure first.");

    for (legacy, canonical) in [
        ("disableModelInvocation: true", "disable-model-invocation"),
        ("modelInvocable: false", "disable-model-invocation"),
        ("userInvocable: false", "user-invocable"),
    ] {
        let bad = format!("---\nname: test\ndescription: desc\n{legacy}\n---\nBody");
        let err = parse_skill_markdown(&bad).expect_err("must reject legacy camelCase");
        assert!(
            matches!(
                err,
                FrontmatterError::UnsupportedLegacyKey {
                    canonical: c, ..
                } if c == canonical
            ),
            "unexpected error for {legacy}: {err:?}"
        );
    }

    // Fallback supports frontmatter-less legacy workspace SKILL.md fixtures when folder name is valid.
    let plain = parse_skill_markdown_with_fallback("# Sample 0\nDetails", Some("sample-0"))
        .expect("fallback parses plain markdown");
    assert_eq!(plain.name, "sample-0");
    assert!(!plain.description.is_empty());
    assert_eq!(plain.content, "# Sample 0\nDetails");
}

#[test]
fn layered_registry_resolves_rank_scope_shadowing_and_host_filter_before_dedup() {
    let mut state = SkillRegistryState::new(2);
    assert_eq!(
        state
            .register_provider(ScopePath::Global, RUNTIME_PROVIDER_NAME)
            .unwrap_err()
            .code,
        SkillErrorCode::ReservedProviderName
    );
    let p_fs = state
        .register_provider(ScopePath::Global, "filesystem")
        .unwrap();
    assert_eq!(
        state
            .register_provider(ScopePath::Global, "filesystem")
            .unwrap_err()
            .code,
        SkillErrorCode::DuplicateProvider
    );

    // Same provider name allowed in different scope layer.
    let tenant = ScopePath::for_tenant("t1");
    let p_tenant = state
        .register_provider(tenant.clone(), "filesystem")
        .unwrap();
    assert!(state.is_provider_active(&p_fs));
    assert!(state.is_provider_active(&p_tenant));

    // Register runtime skill in Global layer (rank 250).
    let added = state
        .register_runtime(
            ScopePath::Global,
            SkillRegistration {
                name: "computer-use".into(),
                description: "Built-in CUA rules".into(),
                when_to_use: None,
                invocation: None,
                source: "runtime".into(),
                provider: None,
                path: None,
                resource_base: None,
                allowed_tools: vec![],
                resources: vec![],
                version: None,
                content: "Follow CUA safety.".into(),
                metadata: None,
            },
        )
        .unwrap();
    assert!(added);
    // Duplicate runtime skill in same layer is first-wins (returns false).
    let dup = state
        .register_runtime(
            ScopePath::Global,
            SkillRegistration {
                name: "computer-use".into(),
                description: "Duplicate".into(),
                when_to_use: None,
                invocation: None,
                source: "runtime".into(),
                provider: None,
                path: None,
                resource_base: None,
                allowed_tools: vec![],
                resources: vec![],
                version: None,
                content: "Dup".into(),
                metadata: None,
            },
        )
        .unwrap();
    assert!(!dup);

    // Test surpassing DSH limitation #3:
    // Local higher-rank candidate (rank 100, host=None) must NOT shadow remote candidate (rank 200, host="sandbox-1")
    // when lookup.host_is_only_machine == true!
    let lookup_remote = SkillLookupOptions {
        cwd: Some("/work".into()),
        host: Some("sandbox-1".into()),
        host_is_only_machine: true,
    };
    let local_unusable = SkillCandidate {
        summary: summary(
            "deploy",
            "Local deploy",
            "project-agistack",
            "filesystem",
            Some(SkillResourceBase::Directory {
                path: "/host/local/.agistack/skills/deploy".into(),
                host: None,
            }),
        ),
        rank: ranks::PROJECT_AGISTACK,
        locator: json!({"path": "local"}),
        metadata: None,
    };
    let remote_usable = SkillCandidate {
        summary: summary(
            "deploy",
            "Remote deploy",
            "project-agents",
            "filesystem",
            Some(SkillResourceBase::Directory {
                path: "/work/.agents/skills/deploy".into(),
                host: Some("sandbox-1".into()),
            }),
        ),
        rank: ranks::PROJECT_AGENTS,
        locator: json!({"path": "remote"}),
        metadata: None,
    };
    let tenant_override = SkillCandidate {
        summary: summary(
            "computer-use",
            "Tenant override beats Global runtime regardless of rank",
            "bundled",
            "filesystem",
            None,
        ),
        rank: ranks::BUNDLED,
        locator: json!({"path": "tenant"}),
        metadata: None,
    };

    let merged = state
        .merge_layers(
            vec![
                LayerCollectionInput {
                    scope: ScopePath::Global,
                    provider_candidates: vec![(
                        "filesystem".into(),
                        0,
                        vec![local_unusable, remote_usable],
                    )],
                    complete: true,
                },
                LayerCollectionInput {
                    scope: tenant.clone(),
                    provider_candidates: vec![("filesystem".into(), 1, vec![tenant_override])],
                    complete: true,
                },
            ],
            &lookup_remote,
        )
        .unwrap();

    assert!(merged.complete);
    let names: Vec<&str> = merged.summaries.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["computer-use", "deploy"]);
    assert_eq!(
        merged.summaries[0].description,
        "Tenant override beats Global runtime regardless of rank"
    );
    assert_eq!(merged.summaries[1].description, "Remote deploy");

    // Stale provider invalidation after unregister does nothing.
    let rev_before = state.revision();
    assert!(state.unregister_provider(&p_fs));
    assert!(!state.is_provider_active(&p_fs));
    assert!(state.revision() > rev_before);
    let rev_after = state.revision();
    assert!(!state.invalidate_for_provider(&p_fs));
    assert_eq!(state.revision(), rev_after);
}

#[test]
fn canonical_rendering_digest_gestures_and_path_filters() {
    let rendered = render_skill_content(
        "rust-perf",
        "filesystem",
        Some(&SkillResourceBase::Directory {
            path: "/work/.agents/skills/rust-perf".into(),
            host: Some("sandbox-1".into()),
        }),
        "Use cargo bench.",
    );
    assert!(rendered.starts_with("<skill_content name=\"rust-perf\">\n<skill_resources>\n"));
    assert!(rendered.contains(
        "Base directory for this skill: /work/.agents/skills/rust-perf on host \"sandbox-1\""
    ));
    assert!(rendered.contains(
        "<skill_instructions>\nUse cargo bench.\n</skill_instructions>\n</skill_content>"
    ));

    assert_eq!(
        catalog_description("  hello\n\tworld  ", 500),
        "hello world"
    );
    assert_eq!(catalog_description("abcdefghij", 6), "abc...");

    let entries = vec![SkillCatalogEntry {
        name: "rust-perf".into(),
        description: "Fast <script> & safe".into(),
    }];
    let d_complete = digest_catalog_entries(&entries, false);
    let d_incomplete = digest_catalog_entries(&entries, true);
    assert_ne!(d_complete, d_incomplete);

    let initial = render_catalog_initial(&entries, false);
    assert!(initial.contains("<system-reminder>"));
    assert!(initial.contains("<available_skills>"));
    assert!(initial.contains("- `rust-perf`: Fast &lt;script&gt; &amp; safe"));
    assert!(initial.contains("`skill`"));
    assert!(initial.contains("do not call the `skill` tool again"));

    let empty_update = render_catalog_update(&[], false);
    assert!(empty_update.contains("No skills are currently available through the `skill` tool"));

    let gestures = extract_slash_skill_gestures(
        "/rust-perf please check /usr/bin and 5/8 then /db-tuning and /rust-perf again /BadName /plan.",
    );
    assert_eq!(gestures, vec!["rust-perf", "db-tuning"]);

    assert!(is_potential_skill_rel_path(&["flat.md"], false));
    assert!(is_potential_skill_rel_path(
        &["rust-perf", "SKILL.md"],
        false
    ));
    assert!(!is_potential_skill_rel_path(
        &["rust-perf", "scripts", "run.sh"],
        false
    ));
    assert!(!is_potential_skill_rel_path(&[".system", "SKILL.md"], true));
    assert!(is_usable_on_host(
        &SkillLookupOptions {
            cwd: None,
            host: Some("box".into()),
            host_is_only_machine: true,
        },
        Some(&SkillResourceBase::Url {
            url: "https://example.com/skill".into()
        }),
    ));
}
