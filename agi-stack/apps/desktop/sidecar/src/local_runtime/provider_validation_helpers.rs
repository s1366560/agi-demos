//! Provider URL/credential/routing validation and managed resource scope helpers.

use super::*;

pub(super) fn provider_probe_request_error(detail: &'static str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "detail": detail })),
    )
}

pub(super) fn provider_probe_revision_conflict(
    expected: u64,
    actual: u64,
) -> (StatusCode, Json<Value>) {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "code": "provider_revision_changed",
            "detail": "the provider changed while the connection test was running; retry with the latest configuration",
            "expected_revision": expected,
            "actual_revision": actual,
        })),
    )
}

pub(super) async fn get_llm_provider_usage(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    Path(provider_id): Path<String>,
) -> LocalJsonResult {
    let tenant_id = &authenticated.workspace.tenant_id;
    state
        .session_store
        .managed_resource(
            ManagedResourceKind::Provider,
            "tenant",
            tenant_id,
            &provider_id,
        )
        .map_err(local_store_error)?
        .ok_or_else(|| resource_registry_error(ResourceRegistryError::NotFound))?;
    let statistics = state
        .session_store
        .llm_provider_usage_statistics(&provider_id, tenant_id)
        .map_err(local_store_error)?;
    Ok(Json(json!({
        "provider_id": provider_id,
        "tenant_id": tenant_id,
        "availability": "available",
        "statistics": statistics,
    })))
}

pub(super) async fn list_managed_skills(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    Query(query): Query<ManagedResourceListQuery>,
) -> LocalJsonResult {
    ensure_tenant_scope(&authenticated, query.tenant_id.as_deref())?;
    ensure_project_scope(&authenticated, query.project_id.as_deref())?;
    let mut items = state
        .session_store
        .list_managed_resources(
            ManagedResourceKind::Skill,
            "tenant",
            &authenticated.workspace.tenant_id,
        )
        .map_err(local_store_error)?;
    items.extend(
        state
            .session_store
            .list_managed_resources(
                ManagedResourceKind::Skill,
                "project",
                &authenticated.workspace.project_id,
            )
            .map_err(local_store_error)?,
    );
    Ok(Json(json!({ "items": items })))
}

pub(super) async fn list_managed_agents(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    Query(query): Query<ManagedResourceListQuery>,
) -> LocalJsonResult {
    ensure_tenant_scope(&authenticated, query.tenant_id.as_deref())?;
    ensure_project_scope(&authenticated, query.project_id.as_deref())?;
    let items = state
        .session_store
        .list_managed_resources(
            ManagedResourceKind::Agent,
            "project",
            &authenticated.workspace.project_id,
        )
        .map_err(local_store_error)?;
    Ok(Json(json!({ "items": items })))
}

pub(super) fn ensure_tenant_scope(
    authenticated: &AuthenticatedContext,
    requested: Option<&str>,
) -> Result<(), (StatusCode, Json<Value>)> {
    if requested
        .map(|tenant_id| tenant_id != authenticated.workspace.tenant_id)
        .unwrap_or(false)
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "request is outside the active tenant context" })),
        ));
    }
    Ok(())
}

pub(super) fn ensure_project_scope(
    authenticated: &AuthenticatedContext,
    requested: Option<&str>,
) -> Result<(), (StatusCode, Json<Value>)> {
    if requested
        .map(|project_id| project_id != authenticated.workspace.project_id)
        .unwrap_or(false)
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "request is outside the active project context" })),
        ));
    }
    Ok(())
}

pub(super) fn normalized_optional(
    value: Option<String>,
    label: &str,
) -> Result<Option<String>, (StatusCode, Json<Value>)> {
    value
        .map(|value| {
            let value = value.trim().to_string();
            if value.is_empty() {
                Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({ "detail": format!("{label} cannot be empty") })),
                ))
            } else {
                Ok(value)
            }
        })
        .transpose()
}

pub(super) fn validated_local_provider_base_url(
    raw_url: &str,
) -> Result<String, (StatusCode, Json<Value>)> {
    let raw_url = raw_url.trim().trim_end_matches('/');
    let url = Url::parse(raw_url).map_err(|_| invalid_local_provider_base_url())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none()
        || url.port() == Some(0)
        || url.query().is_some()
        || url.fragment().is_some()
        || (url.scheme() == "http" && !local_provider_host(&url))
    {
        return Err(invalid_local_provider_base_url());
    }
    Ok(raw_url.to_string())
}

pub(super) fn normalized_runtime_provider_base_url(
    provider_type: &str,
    raw_url: &str,
) -> Result<String, (StatusCode, Json<Value>)> {
    let base_url = validated_local_provider_base_url(raw_url)?;
    if provider_type != "anthropic" {
        return Ok(base_url);
    }
    let mut url = Url::parse(&base_url).map_err(|_| invalid_local_provider_base_url())?;
    if url.path().is_empty() || url.path() == "/" {
        url.set_path("/v1");
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

pub(super) fn local_provider_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

pub(super) fn invalid_local_provider_base_url() -> (StatusCode, Json<Value>) {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "detail": "provider base URL must be a valid HTTPS endpoint or a loopback HTTP endpoint without userinfo, query, or fragment"
        })),
    )
}

pub(super) fn normalized_model_ids(models: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    models
        .into_iter()
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty() && seen.insert(model.clone()))
        .collect()
}

pub(super) fn normalized_runtime_credential(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

pub(super) fn normalized_environment_variable_name(
    value: &str,
) -> Result<String, (StatusCode, Json<Value>)> {
    let value = value.trim();
    let mut characters = value.chars();
    let first = characters.next();
    let valid = value.len() <= 128
        && first.is_some_and(|character| character == '_' || character.is_ascii_alphabetic())
        && characters.all(|character| character == '_' || character.is_ascii_alphanumeric());
    if !valid {
        return Err(provider_probe_request_error(
            "environment variable name must contain only ASCII letters, numbers, and underscores",
        ));
    }
    Ok(value.to_string())
}

pub(super) fn normalized_provider_environment_variable(
    provider_type: &str,
    base_url: &str,
    value: &str,
) -> Result<String, (StatusCode, Json<Value>)> {
    let value = normalized_environment_variable_name(value)?;
    let official_credential = match (provider_type, value.as_str()) {
        ("openai", "OPENAI_API_KEY") => Some(("api.openai.com", None, true)),
        ("anthropic", "ANTHROPIC_API_KEY") => Some(("api.anthropic.com", None, true)),
        ("openai_compatible", "KIMI_API_KEY") => Some(("api.kimi.com", Some("/coding/v1"), true)),
        ("openai_compatible", "ARK_API_KEY" | "VOLCENGINE_API_KEY") => {
            Some(("ark.cn-beijing.volces.com", Some("/api/v3"), false))
        }
        _ => None,
    };
    let credential_destination = Url::parse(base_url).ok().is_some_and(|url| {
        let Some((expected_host, expected_path, allow_loopback)) = official_credential else {
            return false;
        };
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return false;
        }
        let official_origin = url.scheme() == "https"
            && url
                .host_str()
                .is_some_and(|host| host.eq_ignore_ascii_case(expected_host))
            && url.port_or_known_default() == Some(443)
            && expected_path.map_or(true, |path| url.path().trim_end_matches('/') == path);
        official_origin
            || (allow_loopback
                && matches!(url.scheme(), "http" | "https")
                && local_provider_host(&url))
    });
    if !credential_destination {
        return Err(provider_probe_request_error(concat!(
            "environment credentials require the provider standard variable and an ",
            "official HTTPS or loopback endpoint"
        )));
    }
    Ok(value)
}

pub(super) fn validate_provider_auth_fields(
    auth_method: &str,
    api_key_present: bool,
    environment_variable_present: bool,
) -> Result<(), (StatusCode, Json<Value>)> {
    match auth_method {
        "api_key" if environment_variable_present => Err(provider_probe_request_error(
            "environment_variable is not allowed with api_key authentication",
        )),
        "environment" if api_key_present => Err(provider_probe_request_error(
            "api_key is not allowed with environment authentication",
        )),
        "none" if api_key_present || environment_variable_present => {
            Err(provider_probe_request_error(
                "credential fields are not allowed without authentication",
            ))
        }
        _ => Ok(()),
    }
}

pub(super) fn provider_environment_variable(provider: &Value) -> Option<&str> {
    if provider.get("auth_method").and_then(Value::as_str) != Some("environment") {
        return None;
    }
    let provider_type = provider.get("provider_type")?.as_str()?.trim();
    let base_url = provider.get("base_url")?.as_str()?.trim();
    let value = provider.get("environment_variable")?.as_str()?.trim();
    normalized_provider_environment_variable(provider_type, base_url, value)
        .is_ok()
        .then_some(value)
}

pub(super) fn resolved_environment_credential(provider: &Value) -> Option<String> {
    let variable = provider_environment_variable(provider)?;
    std::env::var(variable)
        .ok()
        .and_then(|value| normalized_runtime_credential(&value))
}

pub(super) fn provider_probe_auth_method(auth_method: &str) -> &str {
    if auth_method == "environment" {
        "api_key"
    } else {
        auth_method
    }
}

pub(super) fn provider_connection_binding_digest(
    provider_type: &str,
    base_url: &str,
    auth_method: &str,
    environment_variable: Option<&str>,
) -> String {
    let mut digest = Sha256::new();
    digest.update(b"memstack-llm-provider-connection-v1\0");
    digest.update(provider_type.as_bytes());
    digest.update(b"\0");
    digest.update(base_url.as_bytes());
    digest.update(b"\0");
    digest.update(auth_method.as_bytes());
    digest.update(b"\0");
    if let Some(environment_variable) = environment_variable {
        digest.update(environment_variable.as_bytes());
    }
    format!("{:x}", digest.finalize())
}

pub(super) fn provider_credential_binding(provider: &Value) -> Option<String> {
    let provider_type = provider.get("provider_type")?.as_str()?.trim();
    let base_url = provider.get("base_url")?.as_str()?.trim();
    let auth_method = provider
        .get("auth_method")
        .and_then(Value::as_str)
        .unwrap_or("api_key")
        .trim();
    if !runtime_provider_supported(provider_type) || auth_method != "api_key" {
        return None;
    }
    let base_url = normalized_runtime_provider_base_url(provider_type, base_url).ok()?;
    Some(provider_credential_binding_digest(
        provider_type,
        &base_url,
        auth_method,
    ))
}

pub(super) fn runtime_provider_supported(provider_type: &str) -> bool {
    matches!(provider_type, "openai" | "openai_compatible" | "anthropic")
}

pub(super) fn runtime_binding_from_provider(provider: &Value) -> Option<ProviderRuntimeBinding> {
    if provider.get("is_active").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let provider_type = provider.get("provider_type")?.as_str()?.trim();
    let base_url = provider.get("base_url")?.as_str()?.trim();
    let model = provider.get("llm_model")?.as_str()?.trim();
    let auth_method = provider
        .get("auth_method")
        .and_then(Value::as_str)
        .unwrap_or("api_key")
        .trim();
    let base_url = normalized_runtime_provider_base_url(provider_type, base_url).ok()?;
    if !runtime_provider_supported(provider_type)
        || base_url.is_empty()
        || model.is_empty()
        || !matches!(auth_method, "api_key" | "environment" | "none")
        || (auth_method == "environment" && provider_environment_variable(provider).is_none())
    {
        return None;
    }
    Some(ProviderRuntimeBinding {
        provider_type: provider_type.to_string(),
        base_url,
        model: model.to_string(),
        auth_method: auth_method.to_string(),
        audio_input_models: provider_audio_declaration::models(provider),
        request_timeout: llm_request_timeout::duration(provider).ok()?,
    })
}

pub(super) fn provider_supports_route_model(provider: &Value, model_id: &str) -> bool {
    provider
        .get("llm_model")
        .and_then(Value::as_str)
        .is_some_and(|model| model.trim() == model_id)
        || provider
            .get("allowed_models")
            .and_then(Value::as_array)
            .is_some_and(|models| {
                models
                    .iter()
                    .any(|model| model.as_str().is_some_and(|model| model.trim() == model_id))
            })
}

pub(super) fn routing_targets_for_role(
    policy: &Value,
    role: LlmWorkloadRole,
) -> Result<Vec<LlmRouteTarget>, String> {
    let roles_value = policy
        .get("roles")
        .and_then(Value::as_object)
        .ok_or_else(|| "routing policy roles must be an object".to_string())?;
    if roles_value.len() != 4
        || ["default", "fast", "coding", "vision"]
            .into_iter()
            .any(|role| !roles_value.contains_key(role))
    {
        return Err("routing policy roles must contain every supported role".to_string());
    }
    let roles = serde_json::from_value::<LlmRoutingRoles>(Value::Object(roles_value.clone()))
        .map_err(|error| error.to_string())?;
    let primary = configured_routing_target(&roles, role)
        .cloned()
        .or_else(|| roles.default.clone());
    let mut seen = HashSet::new();
    let mut targets = Vec::new();
    if let Some(primary) = primary {
        ensure_stored_route_target(&primary)?;
        seen.insert(primary.clone());
        targets.push(primary);
    }
    let fallbacks = policy
        .get("fallbacks")
        .and_then(Value::as_array)
        .ok_or_else(|| "routing policy fallbacks must be an array".to_string())?;
    for fallback in fallbacks {
        let fallback = serde_json::from_value::<LlmRouteTarget>(fallback.clone())
            .map_err(|error| error.to_string())?;
        ensure_stored_route_target(&fallback)?;
        if seen.insert(fallback.clone()) {
            targets.push(fallback);
        }
    }
    Ok(targets)
}

pub(super) fn ensure_stored_route_target(target: &LlmRouteTarget) -> Result<(), String> {
    if target.provider_id.trim().is_empty() || target.model_id.trim().is_empty() {
        return Err("routing policy target identifiers cannot be empty".to_string());
    }
    Ok(())
}

pub(super) fn configured_routing_target(
    roles: &LlmRoutingRoles,
    role: LlmWorkloadRole,
) -> Option<&LlmRouteTarget> {
    match role {
        LlmWorkloadRole::Default => roles.default.as_ref(),
        LlmWorkloadRole::Fast => roles.fast.as_ref(),
        LlmWorkloadRole::Coding => roles.coding.as_ref(),
        LlmWorkloadRole::Vision => roles.vision.as_ref(),
    }
}

pub(super) fn llm_from_runtime_binding(
    binding: ProviderRuntimeBinding,
    credential: Option<String>,
) -> Option<Arc<dyn LlmPort>> {
    let request_timeout = binding.request_timeout;
    if binding.auth_method != "none" && credential.is_none() {
        return None;
    }
    if matches!(
        binding.provider_type.as_str(),
        "openai" | "openai_compatible"
    ) {
        let audio_input_supported = binding.audio_input_models.contains(&binding.model);
        let llm = HttpLlm::new(binding.base_url, binding.model)
            .with_audio_input_support(audio_input_supported);
        let llm = if let Some(credential) = credential {
            llm.with_api_key(credential)
        } else {
            llm
        };
        return Some(llm_request_timeout::RequestTimedLlm::wrap(
            Arc::new(llm),
            request_timeout,
        ));
    }
    if binding.provider_type == "anthropic" {
        let llm = AnthropicLlm::new(binding.base_url, binding.model);
        let llm = if let Some(credential) = credential {
            llm.with_api_key(credential)
        } else {
            llm
        };
        return Some(llm_request_timeout::RequestTimedLlm::wrap(
            Arc::new(AnthropicAgentLlm { inner: llm }),
            request_timeout,
        ));
    }
    None
}

pub(super) fn ensure_provider_manager(
    authenticated: &AuthenticatedContext,
) -> Result<(), (StatusCode, Json<Value>)> {
    if matches!(authenticated.membership_role.as_str(), "owner" | "admin") {
        return Ok(());
    }
    Err((
        StatusCode::FORBIDDEN,
        Json(json!({ "detail": "provider management requires tenant owner access" })),
    ))
}

pub(super) fn ensure_managed_resource_manager(
    authenticated: &AuthenticatedContext,
) -> Result<(), (StatusCode, Json<Value>)> {
    if matches!(authenticated.membership_role.as_str(), "owner" | "admin") {
        return Ok(());
    }
    Err((
        StatusCode::FORBIDDEN,
        Json(json!({
            "code": "resource_manager_required",
            "detail": "managed resource mutation requires tenant owner access",
        })),
    ))
}
