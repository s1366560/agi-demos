use crate::model::{is_valid_skill_name, SkillInvocationPolicy};
use serde_json::{Map, Value};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FrontmatterError {
    #[error("missing YAML frontmatter")]
    MissingFrontmatter,
    #[error("invalid YAML frontmatter: {0}")]
    InvalidYaml(String),
    #[error("frontmatter requires non-empty 'name' and 'description'")]
    MissingRequiredField,
    #[error("invalid skill name '{0}': must be kebab-case")]
    InvalidName(String),
    #[error("frontmatter field '{legacy}' is unsupported; use '{canonical}'")]
    UnsupportedLegacyKey {
        legacy: &'static str,
        canonical: &'static str,
    },
    #[error("frontmatter field '{field}' must be a boolean")]
    InvalidBoolean { field: &'static str },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedSkillMarkdown {
    pub name: String,
    pub description: String,
    pub when_to_use: Option<String>,
    pub invocation: SkillInvocationPolicy,
    pub allowed_tools: Vec<String>,
    pub resources: Vec<String>,
    pub version: Option<String>,
    pub metadata: Option<Map<String, Value>>,
    pub content: String,
}

/// Splits leading YAML frontmatter (`---` ... `---`) on line boundaries, ignoring BOM and CRLF.
pub fn split_frontmatter(raw: &str) -> (Option<&str>, &str) {
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let Some(first_nl) = trimmed.find('\n') else {
        return (None, trimmed);
    };
    let first_line = trimmed[..first_nl]
        .strip_suffix('\r')
        .unwrap_or(&trimmed[..first_nl]);
    if first_line != "---" {
        return (None, trimmed);
    }
    let start = first_nl + 1;
    let mut line_start = start;
    while line_start <= trimmed.len() {
        let next_nl = trimmed[line_start..].find('\n').map(|idx| line_start + idx);
        let line_end = next_nl.unwrap_or(trimmed.len());
        let line = trimmed[line_start..line_end]
            .strip_suffix('\r')
            .unwrap_or(&trimmed[line_start..line_end]);
        if line == "---" {
            let fm = &trimmed[start..line_start];
            let body_start = next_nl.map_or(trimmed.len(), |nl| nl + 1);
            return (Some(fm), &trimmed[body_start..]);
        }
        let Some(nl) = next_nl else {
            return (None, trimmed);
        };
        line_start = nl + 1;
    }
    (None, trimmed)
}

/// Strict DSH-compatible `SKILL.md` frontmatter parser.
pub fn parse_skill_markdown(raw: &str) -> Result<ParsedSkillMarkdown, FrontmatterError> {
    parse_internal(raw, None)
}

/// Parses `SKILL.md`, allowing frontmatter-less legacy markdown files when `fallback_name` is a
/// valid kebab-case skill name. Any present frontmatter is still strictly validated fail-closed.
pub fn parse_skill_markdown_with_fallback(
    raw: &str,
    fallback_name: Option<&str>,
) -> Result<ParsedSkillMarkdown, FrontmatterError> {
    parse_internal(raw, fallback_name)
}

fn parse_internal(
    raw: &str,
    fallback_name: Option<&str>,
) -> Result<ParsedSkillMarkdown, FrontmatterError> {
    let (fm_opt, body) = split_frontmatter(raw);
    let Some(fm) = fm_opt else {
        let Some(fb) = fallback_name else {
            return Err(FrontmatterError::MissingFrontmatter);
        };
        if !is_valid_skill_name(fb) {
            return Err(FrontmatterError::InvalidName(fb.to_string()));
        }
        let content = body.trim().to_string();
        let description = infer_fallback_description(fb, &content);
        return Ok(ParsedSkillMarkdown {
            name: fb.to_string(),
            description,
            when_to_use: None,
            invocation: SkillInvocationPolicy::default(),
            allowed_tools: Vec::new(),
            resources: Vec::new(),
            version: None,
            metadata: None,
            content,
        });
    };

    let value: Value =
        serde_yaml::from_str(fm).map_err(|e| FrontmatterError::InvalidYaml(e.to_string()))?;
    let Value::Object(map) = value else {
        return Err(FrontmatterError::InvalidYaml(
            "frontmatter must be a YAML mapping".into(),
        ));
    };

    let invocation = parse_invocation_policy(&map)?;

    let name = non_empty_string(&map, "name")
        .or_else(|| fallback_name.map(str::to_string))
        .ok_or(FrontmatterError::MissingRequiredField)?;
    if !is_valid_skill_name(&name) {
        return Err(FrontmatterError::InvalidName(name));
    }

    let content = body.trim().to_string();
    let description = non_empty_string(&map, "description")
        .or_else(|| fallback_name.map(|_| infer_fallback_description(&name, &content)))
        .ok_or(FrontmatterError::MissingRequiredField)?;

    let when_to_use =
        non_empty_string(&map, "when-to-use").or_else(|| non_empty_string(&map, "whenToUse"));
    let allowed_tools = string_list(&map, "allowed-tools")
        .or_else(|| string_list(&map, "allowed_tools"))
        .unwrap_or_default();
    let resources = string_list(&map, "resources").unwrap_or_default();
    let version = non_empty_string(&map, "version");
    let metadata = match map.get("metadata") {
        Some(Value::Object(obj)) => Some(obj.clone()),
        _ => None,
    };

    Ok(ParsedSkillMarkdown {
        name,
        description,
        when_to_use,
        invocation,
        allowed_tools,
        resources,
        version,
        metadata,
        content,
    })
}

fn infer_fallback_description(name: &str, body: &str) -> String {
    body.lines()
        .map(str::trim)
        .map(|l| l.trim_start_matches('#').trim())
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(160).collect::<String>())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("Workspace skill '{name}'"))
}

fn non_empty_string(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn string_list(map: &Map<String, Value>, key: &str) -> Option<Vec<String>> {
    match map.get(key)? {
        Value::Array(items) => {
            let values: Vec<String> = items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            Some(values)
        }
        Value::String(raw) => {
            let values: Vec<String> = raw
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            Some(values)
        }
        _ => None,
    }
}

fn parse_invocation_policy(
    map: &Map<String, Value>,
) -> Result<SkillInvocationPolicy, FrontmatterError> {
    for (legacy, canonical) in [
        ("disableModelInvocation", "disable-model-invocation"),
        ("modelInvocable", "disable-model-invocation"),
        ("userInvocable", "user-invocable"),
    ] {
        if map.contains_key(legacy) {
            return Err(FrontmatterError::UnsupportedLegacyKey { legacy, canonical });
        }
    }
    let disable_model = frontmatter_bool(map, "disable-model-invocation")?;
    let user_invocable = frontmatter_bool(map, "user-invocable")?;
    Ok(SkillInvocationPolicy {
        model_invocable: disable_model != Some(true),
        user_invocable: user_invocable != Some(false),
    })
}

fn frontmatter_bool(
    map: &Map<String, Value>,
    key: &'static str,
) -> Result<Option<bool>, FrontmatterError> {
    let Some(value) = map.get(key) else {
        return Ok(None);
    };
    match value {
        Value::Bool(b) => Ok(Some(*b)),
        Value::Number(n) if n.as_i64() == Some(1) => Ok(Some(true)),
        Value::Number(n) if n.as_i64() == Some(0) => Ok(Some(false)),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok(Some(true)),
            "0" | "false" | "no" | "off" => Ok(Some(false)),
            _ => Err(FrontmatterError::InvalidBoolean { field: key }),
        },
        _ => Err(FrontmatterError::InvalidBoolean { field: key }),
    }
}
