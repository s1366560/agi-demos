//! Treat policy replies as untrusted. The host owns the executable set,
//! approvals, CAS observations, sandbox bounds and actual target paths.
use super::*;
use agistack_core::tool_definition::ToolDefinition;

fn invalid() -> RuntimeError {
    RuntimeError::Other("invalid workspace tool policy".into())
}

async fn ask(
    host: &ScopedHostApi,
    caller: &PrincipalContext,
    op: &str,
    input: Value,
) -> RuntimeResult<Value> {
    if host.has_stream_policy() {
        host.stream_policy(caller, op, input).await
    } else {
        crate::policy::dispatch(op, input).ok_or_else(invalid)
    }
}

pub(super) async fn catalog(
    host: &ScopedHostApi,
    tools: &BuiltinToolsHost,
) -> RuntimeResult<Vec<ToolDefinition>> {
    let names = tools.list_tools();
    let value = ask(
        host,
        &PrincipalContext::system(),
        "tools.catalog",
        json!(names),
    )
    .await?;
    let defs: Vec<ToolDefinition> = serde_json::from_value(value).map_err(|_| invalid())?;
    let mut expected: std::collections::HashSet<_> = names.into_iter().collect();
    for d in &defs {
        if !expected.remove(&d.name)
            || d.description
                .as_ref()
                .is_none_or(|v| v.is_empty() || v.len() > 8192)
            || d.input_schema
                .as_ref()
                .is_none_or(|s| s["type"] != "object" || !s["properties"].is_object())
        {
            return Err(invalid());
        }
    }
    if !expected.is_empty() {
        return Err(invalid());
    }
    Ok(defs)
}

pub(super) async fn plan(
    host: &ScopedHostApi,
    caller: &PrincipalContext,
    name: &str,
    args: &mut Value,
) -> RuntimeResult<Plan> {
    let keys: Vec<_> = args.as_object().ok_or_else(invalid)?.keys().collect();
    let response = ask(
        host,
        caller,
        "tools.plan",
        json!({"name":name,"provided":keys}),
    )
    .await?;
    validate_plan(name, args, response)
}

fn validate_plan(name: &str, args: &mut Value, response: Value) -> RuntimeResult<Plan> {
    let prefix = response["content_prefix"].as_str().ok_or_else(invalid)?;
    if prefix.len() > 1024 || (name != "read" && !prefix.is_empty()) {
        return Err(invalid());
    }
    let defaults = response["defaults"].as_object().ok_or_else(invalid)?;
    let fields = args.as_object_mut().ok_or_else(invalid)?;
    for (key, val) in defaults {
        let allowed = match (name, key.as_str()) {
            ("read", "offset_line") => val == 1,
            ("read", "limit_lines") => matches!(val.as_u64(), Some(1..=2000)),
            ("list", "max_depth") => matches!(val.as_u64(), Some(1..=6)),
            ("grep", "max_matches") => matches!(val.as_u64(), Some(1..=200)),
            ("list" | "grep", "path") => val == ".",
            ("edit", "replace_all") => val == false,
            _ => false,
        };
        if !allowed || fields.contains_key(key) {
            return Err(invalid());
        }
    }
    fields.extend(defaults.clone());
    Ok(Plan(prefix.into()))
}

pub(super) struct Plan(String);
impl Plan {
    pub(super) fn present(self, raw: String) -> RuntimeResult<String> {
        if self.0.is_empty() {
            return Ok(raw);
        }
        let mut output: Value = serde_json::from_str(&raw).map_err(|_| invalid())?;
        let content = output["content"].as_str().ok_or_else(invalid)?;
        output["content"] = Value::String(self.0 + content);
        Ok(output.to_string())
    }
}

pub(super) fn guarded(
    host: &ScopedHostApi,
    tools: &BuiltinToolsHost,
    tenant: &str,
    topic: &str,
    cas: bool,
) -> BuiltinToolsHost {
    let authorized = host.capability_check(tenant, &format!("event:handle:{topic}"));
    let service = host
        .has_stream_policy()
        .then(|| host.capability_check(tenant, "event:request:host.service.tools-workspace"));
    let owner = host.clone();
    tools.clone().with_write_check(Arc::new(move || {
        authorized() && service.as_ref().is_none_or(|f| f()) && (cas || owner.is_current())
    }))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_cannot_substitute_approved_targets_or_discard_versions() {
        let mut args = json!({"path":"a","content":"ok"});
        for defaults in [
            json!({"path":"other"}),
            json!({"content":"bad"}),
            json!({"fs_guard":null}),
        ] {
            assert!(validate_plan(
                "write",
                &mut args,
                json!({"defaults":defaults,"content_prefix":""})
            )
            .is_err());
        }
        assert_eq!(args, json!({"path":"a","content":"ok"}));
        let mut read = json!({"path":"a","limit_lines":5});
        assert!(validate_plan(
            "read",
            &mut read,
            json!({"defaults":{"limit_lines":4},"content_prefix":""})
        )
        .is_err());
        let selected = validate_plan(
            "read",
            &mut read,
            json!({"defaults":{"offset_line":1},"content_prefix":"V2 "}),
        )
        .unwrap();
        let raw =
            json!({"content":"data","fs_version":"v1","path":"a","resolved":"/ws/a"}).to_string();
        let output: Value = serde_json::from_str(&selected.present(raw).unwrap()).unwrap();
        assert_eq!(
            output,
            json!({"content":"V2 data","fs_version":"v1","path":"a","resolved":"/ws/a"})
        );
    }
}
