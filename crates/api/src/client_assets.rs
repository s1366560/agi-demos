//! The graph only exposes active, authorized ESM entries. Imports stay rooted at
//! the plugin revision, so native relative imports never lose the bundle identity.
use std::collections::{BTreeMap, BTreeSet};

use agistack_plugins::ui::ClientModules;
use agistack_runtime::manifest::SHARED_CLIENT_MODULES as SHARED;
use agistack_runtime::PrincipalContext;
use axum::extract::{Extension, OriginalUri, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::client_tickets::{self, AssetAccess};
use crate::contracts_host::{ClientBootGraphDto, ClientBootPluginDto};
use crate::state::ApiState;

const PRIVATE: &str = "private, max-age=31536000, immutable";

pub(crate) fn resource_routes() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/plugins/{id}/modules/{rev}/{*path}", get(module))
        .route("/api/v1/plugins/combo.mjs", get(combo))
        .route("/api/v1/plugins/combo.mjs.map", get(combo))
}

// Resolve in stable topological order. An ungranted dependency, a missing
// module or a cycle hides its dependants without blocking unrelated plugins.
fn ordered(state: &ApiState) -> Vec<(String, ClientModules)> {
    let mut remaining: BTreeMap<_, _> = state
        .kernel
        .active_manifests()
        .into_iter()
        .filter_map(|manifest| {
            Some((
                manifest.id.clone(),
                state.plugin_manager.client_modules(&manifest.id)?,
            ))
        })
        .collect();
    let mut ready = BTreeSet::new();
    let mut result = Vec::new();
    while !remaining.is_empty() {
        let Some(id) = remaining
            .iter()
            .find(|(_, row)| {
                row.imports
                    .iter()
                    .all(|name| SHARED.contains(&name.as_str()) || ready.contains(name))
            })
            .map(|(id, _)| id.clone())
        else {
            break;
        };
        let row = remaining
            .remove(&id)
            .expect("selected from remaining entries");
        ready.insert(id.clone());
        result.push((id, row));
    }
    result
}

fn url(id: &str, rev: &str, path: &str) -> String {
    format!("/api/v1/plugins/{id}/modules/{rev}/{path}")
}

pub(crate) async fn boot_graph(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let mut plugins = Vec::new();
    for (id, row) in ordered(&state) {
        let config = state.plugin_manager.client_config(&id, &principal);
        let entries = row
            .entries
            .iter()
            .map(|entry| url(&id, &row.revision, entry))
            .collect();
        plugins.push(ClientBootPluginDto {
            sandbox: row.sandbox.then_some(true),
            version: Some(row.version),
            plugin_id: id,
            config,
            rev: row.revision,
            entries,
            external_imports: row.imports,
        });
    }
    let graph = ClientBootGraphDto { plugins };
    let mut response = Json(&graph).into_response();
    if principal.auth_method == "jwt" {
        response.headers_mut().insert(
            header::SET_COOKIE,
            client_tickets::issue(&state, &headers, &graph)?,
        );
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn module(
    State(state): State<ApiState>,
    Path((id, rev, path)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let access = AssetAccess::resolve(&state, &headers)?;
    if !access.permits(&id, &rev)
        || !ordered(&state)
            .iter()
            .any(|(name, row)| name == &id && row.revision == rev)
    {
        return Err(StatusCode::NOT_FOUND);
    }
    let (mime, data) = state
        .plugin_manager
        .client_asset(&id, &rev, &path)
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(module_response(mime, data))
}

pub(crate) fn module_response(mime: String, data: Vec<u8>) -> Response {
    (
        [
            (header::CONTENT_TYPE, mime.as_str()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::CONTENT_SECURITY_POLICY,
                "sandbox; default-src 'none'",
            ),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        data,
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entries {
    entries: String,
}

async fn combo(
    State(state): State<ApiState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let access = AssetAccess::resolve(&state, &headers)?;
    combo_response(uri, access, ordered(&state), None)
}

pub(crate) fn combo_response(
    uri: axum::http::Uri,
    access: AssetAccess,
    modules: Vec<(String, ClientModules)>,
    lease: Option<&str>,
) -> Result<Response, StatusCode> {
    if uri.path_and_query().is_none_or(|u| u.as_str().len() > 3072) {
        return Err(StatusCode::URI_TOO_LONG);
    }
    let Query(query) = Query::<Entries>::try_from_uri(&uri).map_err(|_| StatusCode::BAD_REQUEST)?;
    let modules: BTreeMap<_, _> = modules.into_iter().collect();
    let mut seen = BTreeSet::new();
    let mut lines = Vec::new();
    let mut sections = Vec::new();
    for pair in query.entries.split(',') {
        let (id, rev) = pair.split_once('@').ok_or(StatusCode::BAD_REQUEST)?;
        if !seen.insert(id) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let row = modules
            .get(id)
            .filter(|m| m.revision == rev && access.permits(id, rev))
            .ok_or(StatusCode::NOT_FOUND)?;
        for entry in &row.entries {
            let path = if let Some(key) = lease {
                crate::client_leases::module_url(id, key, rev, entry)
            } else {
                url(id, rev, entry)
            };
            let line = format!("import {};", json!(path));
            if uri.path().ends_with(".map") {
                sections.push(json!({"offset":{"line":lines.len(),"column":0},
                    "map":{"version":3,"sources":[format!("{path}#import")],"sourcesContent":[line],
                           "names":[],"mappings":"AAAA"}}));
            }
            lines.push(line);
        }
    }
    let mut response = if uri.path().ends_with(".map") {
        Json(json!({"version":3,"file":"combo.mjs","sections":sections})).into_response()
    } else {
        lines.push(format!(
            "//# sourceMappingURL=combo.mjs.map?entries={}",
            query.entries
        ));
        (
            [(
                header::CONTENT_TYPE,
                "application/javascript; charset=utf-8",
            )],
            lines.join("\n"),
        )
            .into_response()
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if lease.is_some() {
            "private, no-store"
        } else {
            PRIVATE
        }),
    );
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}
