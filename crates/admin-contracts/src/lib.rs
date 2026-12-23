//! Wire DTO contracts for the AGI Stack SaaS Admin Portal (`apps/admin-api` <-> `apps/admin-web`).

pub mod audit;
pub mod auth;
pub mod infra;
pub mod quota;
pub mod resources;
pub mod tenant;

pub use audit::*;
pub use auth::*;
pub use infra::*;
pub use quota::*;
pub use resources::*;
pub use tenant::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_role_and_tenant_status_roundtrip() {
        for role in [
            PlatformRoleDto::PlatformSuperadmin,
            PlatformRoleDto::PlatformOperator,
            PlatformRoleDto::PlatformAuditor,
        ] {
            assert_eq!(PlatformRoleDto::parse(role.as_str()), Some(role));
        }
        assert_eq!(PlatformRoleDto::parse("unknown"), None);

        for status in [
            AdminTenantStatus::Active,
            AdminTenantStatus::Suspended,
            AdminTenantStatus::Deprovisioning,
        ] {
            assert_eq!(AdminTenantStatus::parse(status.as_str()), Some(status));
        }

        for mode in [
            ClusterIsolationMode::Shared,
            ClusterIsolationMode::Dedicated,
        ] {
            assert_eq!(ClusterIsolationMode::parse(mode.as_str()), Some(mode));
        }

        for dim in [
            QuotaDimension::Members,
            QuotaDimension::ApiKeys,
            QuotaDimension::Sessions,
            QuotaDimension::UiLeases,
            QuotaDimension::ConcurrentTurns,
            QuotaDimension::ConcurrentSandboxes,
            QuotaDimension::StorageBytes,
            QuotaDimension::MonthlyModelTokens,
            QuotaDimension::SandboxVcpuMillis,
            QuotaDimension::SandboxMemoryMb,
            QuotaDimension::ModelCostUsd,
            QuotaDimension::TenantClusterCpuMillis,
            QuotaDimension::TenantClusterMemoryMb,
        ] {
            assert_eq!(QuotaDimension::parse(dim.as_str()), Some(dim));
        }
    }

    #[test]
    fn quota_usage_summary_preserves_unsupported_state_in_json() {
        let item = QuotaUsageItemDto {
            dimension: QuotaDimension::ModelCostUsd,
            unit: "usd".into(),
            support: QuotaMeteringSupport::Unsupported,
            used: None,
            reserved: 0,
            limit: None,
            note: "Authoritative model cost billing is not enabled".into(),
        };
        let encoded = serde_json::to_string(&item).expect("serialize quota item");
        let decoded: QuotaUsageItemDto =
            serde_json::from_str(&encoded).expect("deserialize quota item");
        assert_eq!(decoded, item);
        assert_eq!(decoded.support, QuotaMeteringSupport::Unsupported);
    }

    #[test]
    fn api_key_status_derivation_matches_identity_expiry_boundary() {
        let now = 1_750_000_000_000_i64;
        assert_eq!(
            AdminApiKeyStatus::derive(None, None, now),
            AdminApiKeyStatus::Active
        );
        assert!(AdminApiKeyStatus::Active.is_active());
        assert_eq!(
            AdminApiKeyStatus::derive(Some(now + 1), None, now),
            AdminApiKeyStatus::Active
        );
        assert_eq!(
            AdminApiKeyStatus::derive(Some(now), None, now),
            AdminApiKeyStatus::Expired
        );
        assert!(!AdminApiKeyStatus::Expired.is_active());
        assert_eq!(
            AdminApiKeyStatus::derive(Some(now - 60_000), None, now),
            AdminApiKeyStatus::Expired
        );
        assert_eq!(
            AdminApiKeyStatus::derive(None, Some(now - 10), now),
            AdminApiKeyStatus::Revoked
        );
        assert_eq!(
            AdminApiKeyStatus::derive(Some(now - 60_000), Some(now - 10), now),
            AdminApiKeyStatus::Revoked
        );
        for st in [
            AdminApiKeyStatus::Active,
            AdminApiKeyStatus::Expired,
            AdminApiKeyStatus::Revoked,
        ] {
            assert_eq!(AdminApiKeyStatus::parse(st.as_str()), Some(st));
        }
    }
}
