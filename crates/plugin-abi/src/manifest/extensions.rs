use super::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub enum RouteResponseMode {
    #[default]
    Unary,
    SseStream,
    DuplexWs,
}

impl RouteResponseMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unary => "unary",
            Self::SseStream => "sse_stream",
            Self::DuplexWs => "duplex_ws",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginProjectionSpec {
    pub id: String,
    pub event_types: Vec<String>,
    #[serde(default = "empty_state")]
    #[cfg_attr(test, ts(type = "Record<string, import('../json').Json>"))]
    pub initial_state: Value,
}

fn empty_state() -> Value {
    json!({})
}

pub(super) fn validate_projections(specs: &[PluginProjectionSpec]) -> Result<(), String> {
    let mut ids = BTreeSet::new();
    for spec in specs {
        if !(1..=64).contains(&spec.id.len())
            || !spec.id.bytes().enumerate().all(|(i, b)| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || i > 0 && b"._-".contains(&b)
            })
            || !ids.insert(&spec.id)
            || spec.event_types.is_empty()
            || spec.event_types.iter().any(|event| event.trim().is_empty())
            || !spec.initial_state.is_object()
        {
            return Err(format!("invalid or duplicate projection '{}'", spec.id));
        }
    }
    Ok(())
}
