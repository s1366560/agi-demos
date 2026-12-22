//! Personal notification switches live next to the host identity, not in the
//! shared plugin configuration. No messages, actions or evidence are stored.
use crate::tenant_store::IdentityBacking;
use crate::TenantUserStore;
use rusqlite::params;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationPreference {
    pub plugin_id: String,
    pub enabled: bool,
    pub revision: u32,
}

impl TenantUserStore {
    pub fn notification_preferences(
        &self,
        profile: &str,
        tenant_id: &str,
        user_id: &str,
    ) -> Result<Vec<NotificationPreference>, String> {
        let conn_lock = match &self.backing {
            IdentityBacking::External(backend) => {
                return backend.notification_preferences(profile, tenant_id, user_id);
            }
            IdentityBacking::Sqlite(conn) => conn,
        };
        let conn = conn_lock.lock().map_err(|_| "identity db lock poisoned")?;
        let mut query = conn
            .prepare(
                "SELECT plugin_id, enabled, revision FROM host_notification_preferences
             WHERE profile = ?1 AND tenant_id = ?2 AND user_id = ?3 ORDER BY plugin_id",
            )
            .map_err(|e| e.to_string())?;
        let rows = query
            .query_map(params![profile, tenant_id, user_id], |row| {
                Ok(NotificationPreference {
                    plugin_id: row.get(0)?,
                    enabled: row.get(1)?,
                    revision: row.get(2)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// A missing row means enabled at revision zero. Keep enabled rows after
    /// unmuting so an older device cannot replay its initial mute.
    pub fn set_notification_preference(
        &self,
        profile: &str,
        tenant_id: &str,
        user_id: &str,
        plugin_id: &str,
        enabled: bool,
        expected_revision: u32,
    ) -> Result<bool, String> {
        let conn_lock = match &self.backing {
            IdentityBacking::External(backend) => {
                return backend.set_notification_preference(
                    profile,
                    tenant_id,
                    user_id,
                    plugin_id,
                    enabled,
                    expected_revision,
                );
            }
            IdentityBacking::Sqlite(conn) => conn,
        };
        let conn = conn_lock.lock().map_err(|_| "identity db lock poisoned")?;
        let changed = if expected_revision == 0 {
            conn.execute(
                "INSERT INTO host_notification_preferences
                 (profile, tenant_id, user_id, plugin_id, enabled, revision)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1) ON CONFLICT DO NOTHING",
                params![profile, tenant_id, user_id, plugin_id, enabled],
            )
        } else {
            conn.execute(
                "UPDATE host_notification_preferences SET enabled = ?5, revision = revision + 1
                 WHERE profile = ?1 AND tenant_id = ?2 AND user_id = ?3 AND plugin_id = ?4
                 AND revision = ?6",
                params![
                    profile,
                    tenant_id,
                    user_id,
                    plugin_id,
                    enabled,
                    expected_revision
                ],
            )
        }
        .map_err(|e| e.to_string())?;
        Ok(changed == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_preferences_survive_reopen_and_are_scoped_to_identity_and_profile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.db");
        let db = TenantUserStore::open_file(&path).unwrap();
        assert!(db
            .set_notification_preference("desktop", "t", "u", "p", false, 0)
            .unwrap());
        drop(db);
        let db = TenantUserStore::open_file(&path).unwrap();
        assert_eq!(
            db.notification_preferences("desktop", "t", "u").unwrap(),
            vec![NotificationPreference {
                plugin_id: "p".into(),
                enabled: false,
                revision: 1
            }]
        );
        for (profile, tenant, user) in [
            ("cloud", "t", "u"),
            ("desktop", "other", "u"),
            ("desktop", "t", "other"),
        ] {
            assert!(db
                .notification_preferences(profile, tenant, user)
                .unwrap()
                .is_empty());
        }
    }

    #[test]
    fn notification_preferences_use_per_instance_compare_and_set_across_connections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.db");
        let first = TenantUserStore::open_file(&path).unwrap();
        let second = TenantUserStore::open_file(&path).unwrap();
        let write = |db: &TenantUserStore, plugin, enabled, revision| {
            db.set_notification_preference("cloud", "t", "u", plugin, enabled, revision)
                .unwrap()
        };
        assert!(!write(&second, "p", false, 1));
        assert!(write(&first, "p", false, 0));
        assert!(!write(&second, "p", true, 0));
        assert!(write(&second, "p.other", false, 0));
        assert!(write(&second, "p", true, 1));
        assert!(!write(&first, "p", false, 1));
        let rows = first.notification_preferences("cloud", "t", "u").unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].enabled);
        assert_eq!(rows[0].revision, 2);
        assert!(!rows[1].enabled);
    }
}
