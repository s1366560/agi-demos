//! Host-owned rendering and notification capabilities. Publishing is always
//! opt-in, even when a package already has permission to render a view.
use super::{
    PluginManifestV2, PluginPermissionsSpec, PluginRouteSpec, RouteAuthMode, RouteResponseMode,
    PLUGIN_SCHEMA_VERSION_V2_1,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const PERM_UI_NOTIFY: &str = "ui:notify";

// Optional in the schema means that the field may be omitted. Explicit null
// and positional arrays must not be interpreted as valid declarations.
pub(super) fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

pub(super) fn declaration<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PluginNotificationSpec>, D::Error> {
    let fields =
        std::collections::BTreeMap::<String, serde_json::Value>::deserialize(deserializer)?;
    let values = serde::de::value::MapDeserializer::new(fields.into_iter());
    PluginNotificationSpec::deserialize(values)
        .map(Some)
        .map_err(serde::de::Error::custom)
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
pub struct PluginNotificationSpec {
    #[cfg_attr(test, ts(type = "Array<'notice' | 'action_required'>"))]
    pub types: Vec<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "Array<'open_record'>"))]
    pub actions: Vec<String>,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(test, ts(optional))]
    pub pending_source: Option<String>,
}

impl PluginPermissionsSpec {
    /// This optional browser permission is never a native service or guest
    /// capability. Compare the full backend contract for retained packages.
    pub fn same_backend_permissions(&self, other: &Self) -> bool {
        self.required == other.required
            && self.declares == other.declares
            && self
                .optional
                .iter()
                .filter(|s| *s != PERM_UI_NOTIFY)
                .eq(other.optional.iter().filter(|s| *s != PERM_UI_NOTIFY))
    }
}

fn segment(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn matches(path: &str, source: &str) -> bool {
    let mut parts = source.split('/');
    path.split('/').all(|p| {
        parts.next().is_some_and(|s| {
            s == p
                || p.strip_prefix('{')
                    .and_then(|v| v.strip_suffix('}'))
                    .is_some_and(segment)
        })
    }) && parts.next().is_none()
}

impl PluginManifestV2 {
    /// The host only restores pending records through a unique authenticated
    /// GET route. A template's registration grant applies to its concrete path.
    pub fn pending_notification_route(&self) -> Option<&PluginRouteSpec> {
        let source = self.ui.notifications.as_ref()?.pending_source.as_ref()?;
        if source.len() > 256 || !source.strip_prefix('/')?.split('/').all(segment) {
            return None;
        }
        let mut routes = self
            .routes
            .iter()
            .filter(|r| r.method.eq_ignore_ascii_case("GET") && matches(&r.path, source));
        let route = routes.next()?;
        (routes.next().is_none()
            && route.response_mode == RouteResponseMode::Unary
            && route.auth == RouteAuthMode::Required
            && route
                .permission
                .as_ref()
                .is_some_and(|p| p == &format!("{}:read", self.id)))
        .then_some(route)
    }

    pub(super) fn validate_notifications(&self) -> Result<(), String> {
        let ui = &self.ui;
        if (ui.isolation.is_some() || ui.notifications.is_some())
            && self.schema_version != PLUGIN_SCHEMA_VERSION_V2_1
        {
            return Err("ui.isolation and ui.notifications require Schema 2.1".into());
        }
        if ui.isolation.is_some() && !ui.sandboxed() {
            return Err("ui.isolation must be sandbox".into());
        }
        let declared = self
            .permissions
            .optional
            .iter()
            .filter(|s| *s == PERM_UI_NOTIFY)
            .count();
        if self
            .permissions
            .required
            .iter()
            .any(|s| s == PERM_UI_NOTIFY)
            || declared != usize::from(ui.notifications.is_some())
        {
            return Err(
                "ui.notifications and one optional ui:notify permission must be declared together"
                    .into(),
            );
        }
        let Some(spec) = &ui.notifications else {
            return Ok(());
        };
        if !ui.sandboxed() {
            return Err("ui.notifications requires ui.isolation = sandbox".into());
        }
        let types: BTreeSet<_> = spec.types.iter().map(String::as_str).collect();
        if types.is_empty()
            || types.len() != spec.types.len()
            || types
                .iter()
                .any(|t| !matches!(*t, "notice" | "action_required"))
        {
            return Err("invalid or duplicate ui.notifications.types".into());
        }
        if !spec.actions.is_empty() && spec.actions != ["open_record"] {
            return Err("ui.notifications.actions only supports open_record".into());
        }
        let mut reasons = BTreeSet::new();
        for reason in &spec.reasons {
            if reason.len() > 64
                || !segment(reason)
                || !reasons.insert(reason)
                || reasons.len() > 32
            {
                return Err("invalid or duplicate ui.notifications.reasons".into());
            }
        }
        if types.contains("action_required")
            && (reasons.is_empty() || spec.actions.is_empty() || spec.pending_source.is_none())
        {
            return Err("action_required requires reasons, open_record and pending_source".into());
        }
        if spec.pending_source.is_some()
            && (!types.contains("action_required") || self.pending_notification_route().is_none())
        {
            return Err("ui.notifications.pending_source must target one authenticated read-only GET route for action_required".into());
        }
        Ok(())
    }
}
