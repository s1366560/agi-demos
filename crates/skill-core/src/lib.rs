//! Pure `wasm32-unknown-unknown`-clean skill domain model, frontmatter parser,
//! layered scope registry, and canonical prompt/content renderer.
//!
//! Zero `tokio`, zero `std::time`, zero direct filesystem I/O.

pub mod frontmatter;
pub mod model;
pub mod registry;
pub mod render;

pub use frontmatter::{
    parse_skill_markdown, parse_skill_markdown_with_fallback, split_frontmatter, FrontmatterError,
    ParsedSkillMarkdown,
};
pub use model::{
    is_usable_on_host, is_valid_skill_name, ranks, validate_candidate, validate_definition,
    validate_runtime_skill, SkillCandidate, SkillCatalogEntry, SkillCatalogSnapshot,
    SkillCatalogSourceMeta, SkillDefinition, SkillError, SkillErrorCode, SkillInvocationPolicy,
    SkillInvocationSourceMeta, SkillLookupOptions, SkillProviderObservation, SkillRegistration,
    SkillResourceBase, SkillSummary, SkillViewOptions, RUNTIME_PROVIDER_NAME,
};
pub use registry::{
    LayerCollectionInput, MergeOutcome, ProviderRegistration, RegisteredProviderMeta,
    SkillCatalogCache, SkillLayer, SkillRegistryState,
};
pub use render::{
    catalog_description, digest_catalog_entries, escape_attr, escape_text,
    extract_slash_skill_gestures, is_potential_skill_rel_path, render_catalog_initial,
    render_catalog_update, render_skill_content, DEFAULT_CATALOG_DESCRIPTION_MAX_LENGTH,
    MIN_CATALOG_DESCRIPTION_MAX_LENGTH,
};
