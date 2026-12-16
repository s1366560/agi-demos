use serde::{Deserialize, Serialize};

/// A scope is a structured identity. An agent belongs to one particular session.
/// Lookups never use path prefixes or an ID without its parent scope.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
// Keep deny_unknown_fields separate so ts-rs can read the tagged wire format.
#[serde(tag = "scope", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub enum ScopePath {
    #[default]
    Global,
    Tenant {
        tenant_id: String,
    },
    Workspace {
        tenant_id: String,
        workspace_id: String,
    },
    Session {
        tenant_id: String,
        workspace_id: String,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        agent_id: Option<String>,
    },
}

impl ScopePath {
    /// Translate the event bus's system broadcast sentinel into a global lookup.
    pub fn for_tenant(tenant: &str) -> Self {
        if tenant == "*" {
            Self::Global
        } else {
            Self::Tenant {
                tenant_id: tenant.into(),
            }
        }
    }

    pub fn for_session(tenant: &str, session_id: &str) -> Self {
        if tenant == "*" || session_id.trim().is_empty() {
            Self::for_tenant(tenant)
        } else {
            Self::Session {
                tenant_id: tenant.into(),
                workspace_id: "default".into(),
                session_id: session_id.into(),
                agent_id: None,
            }
        }
    }

    pub fn tenant_id(&self) -> Option<&str> {
        match self {
            Self::Global => None,
            Self::Tenant { tenant_id }
            | Self::Workspace { tenant_id, .. }
            | Self::Session { tenant_id, .. } => Some(tenant_id),
        }
    }

    pub fn workspace_id(&self) -> Option<&str> {
        match self {
            Self::Workspace { workspace_id, .. } | Self::Session { workspace_id, .. } => {
                Some(workspace_id)
            }
            _ => None,
        }
    }

    /// Reject ambiguous mount identities before performing any registration.
    pub fn validate(&self) -> Result<(), String> {
        fn check(value: &str, field: &str) -> Result<(), String> {
            if value.is_empty()
                || value.trim() != value
                || value == "*"
                || value.contains(char::is_control)
            {
                return Err(format!("invalid scope {field}"));
            }
            Ok(())
        }
        if let Some(tenant) = self.tenant_id() {
            check(tenant, "tenant_id")?;
        }
        if let Some(workspace) = self.workspace_id() {
            check(workspace, "workspace_id")?;
        }
        if let Self::Session {
            session_id,
            agent_id,
            ..
        } = self
        {
            check(session_id, "session_id")?;
            if let Some(agent) = agent_id {
                check(agent, "agent_id")?;
            }
        }
        Ok(())
    }

    /// Most specific first, ending at the global layer.
    pub fn ancestors(&self) -> Vec<Self> {
        let mut path = Vec::with_capacity(5);
        path.push(self.clone());
        if let Self::Session {
            tenant_id,
            workspace_id,
            session_id,
            agent_id,
        } = self
        {
            if agent_id.is_some() {
                path.push(Self::Session {
                    tenant_id: tenant_id.clone(),
                    workspace_id: workspace_id.clone(),
                    session_id: session_id.clone(),
                    agent_id: None,
                });
            }
            path.push(Self::Workspace {
                tenant_id: tenant_id.clone(),
                workspace_id: workspace_id.clone(),
            });
        }
        if let Self::Workspace { tenant_id, .. } | Self::Session { tenant_id, .. } = self {
            path.push(Self::Tenant {
                tenant_id: tenant_id.clone(),
            });
        }
        if self != &Self::Global {
            path.push(Self::Global);
        }
        path
    }
}

#[cfg(test)]
#[test]
fn type_bindings_keep_internal_scope_discriminants() {
    use ts_rs::TS;
    let declaration = ScopePath::decl();
    for kind in ["global", "tenant", "workspace", "session"] {
        assert!(
            declaration.contains(&format!(r#""scope": "{kind}""#)),
            "{declaration}"
        );
    }
    assert!(declaration.contains("agent_id?: string"));
    assert!(serde_json::from_str::<ScopePath>(
        r#"{"scope":"tenant","tenant_id":"a","other":"extra"}"#
    )
    .is_err());
}
