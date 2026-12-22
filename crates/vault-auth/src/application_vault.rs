//! Application-managed encrypted storage for desktop credentials.
//!
//! Ciphertext lives in SQLite while a random per-installation master key is kept in a separate
//! user-private file. This deliberately avoids operating-system credential APIs. It protects a
//! copied database, but cannot defend against malware already running as the same operating-system
//! user because that process can potentially read both files.

use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};

use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
use rusqlite::{params, Connection, OptionalExtension};
use zeroize::Zeroize;

use crate::private_file_permissions;

const VAULT_DIRECTORY: &str = "credential-vault";
const MASTER_KEY_FILE: &str = "master.key";
const DATABASE_FILE: &str = "records.db";
const MASTER_KEY_LENGTH: usize = 32;
const NONCE_LENGTH: usize = 12;
const MAX_RECORD_KEY_LENGTH: usize = 512;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApplicationVaultError {
    InvalidKey,
    InvalidRecord,
    CorruptRecord,
    Unavailable,
}

impl fmt::Display for ApplicationVaultError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey => formatter.write_str("application vault record key is invalid"),
            Self::InvalidRecord => formatter.write_str("application vault record is invalid"),
            Self::CorruptRecord => formatter.write_str("application vault record is corrupt"),
            Self::Unavailable => formatter.write_str("application credential vault is unavailable"),
        }
    }
}

impl std::error::Error for ApplicationVaultError {}

struct ApplicationVaultState {
    connection: Mutex<Connection>,
    master_key: [u8; MASTER_KEY_LENGTH],
}

impl Drop for ApplicationVaultState {
    fn drop(&mut self) {
        self.master_key.zeroize();
    }
}

#[derive(Clone)]
pub struct ApplicationCredentialVault {
    state: Arc<ApplicationVaultState>,
}

impl ApplicationCredentialVault {
    pub fn open(app_data_dir: &Path) -> Result<Self, ApplicationVaultError> {
        let vault_directory = app_data_dir.join(VAULT_DIRECTORY);
        fs::create_dir_all(&vault_directory).map_err(|_| ApplicationVaultError::Unavailable)?;
        set_private_directory_permissions(&vault_directory)?;

        let master_key = load_or_create_master_key(&vault_directory.join(MASTER_KEY_FILE))?;
        let database_path = vault_directory.join(DATABASE_FILE);
        ensure_private_database_file(&database_path)?;
        let connection =
            Connection::open(&database_path).map_err(|_| ApplicationVaultError::Unavailable)?;
        connection
            .execute_batch(
                "PRAGMA trusted_schema = OFF;
                 PRAGMA secure_delete = ON;
                 CREATE TABLE IF NOT EXISTS application_vault_records (
                     record_key TEXT PRIMARY KEY NOT NULL,
                     encrypted_value TEXT NOT NULL
                 );",
            )
            .map_err(|_| ApplicationVaultError::Unavailable)?;

        Ok(Self {
            state: Arc::new(ApplicationVaultState {
                connection: Mutex::new(connection),
                master_key,
            }),
        })
    }

    pub fn put(&self, record_key: &str, plaintext: &str) -> Result<(), ApplicationVaultError> {
        validate_record_key(record_key)?;
        if plaintext.is_empty() {
            return Err(ApplicationVaultError::InvalidRecord);
        }

        let encrypted_value = self.encrypt(record_key, plaintext)?;
        self.connection()?
            .execute(
                "INSERT INTO application_vault_records (record_key, encrypted_value)
                 VALUES (?1, ?2)
                 ON CONFLICT(record_key) DO UPDATE SET encrypted_value = excluded.encrypted_value",
                params![record_key, encrypted_value],
            )
            .map_err(|_| ApplicationVaultError::Unavailable)?;
        Ok(())
    }

    pub fn get(&self, record_key: &str) -> Result<Option<String>, ApplicationVaultError> {
        validate_record_key(record_key)?;
        let encrypted_value = self
            .connection()?
            .query_row(
                "SELECT encrypted_value FROM application_vault_records WHERE record_key = ?1",
                params![record_key],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|_| ApplicationVaultError::Unavailable)?;
        let Some(encrypted_value) = encrypted_value else {
            return Ok(None);
        };

        match self.decrypt(record_key, &encrypted_value) {
            Ok(plaintext) => Ok(Some(plaintext)),
            Err(ApplicationVaultError::CorruptRecord) => {
                self.clear(record_key)?;
                Err(ApplicationVaultError::CorruptRecord)
            }
            Err(error) => Err(error),
        }
    }

    pub fn clear(&self, record_key: &str) -> Result<(), ApplicationVaultError> {
        validate_record_key(record_key)?;
        self.connection()?
            .execute(
                "DELETE FROM application_vault_records WHERE record_key = ?1",
                params![record_key],
            )
            .map_err(|_| ApplicationVaultError::Unavailable)?;
        Ok(())
    }

    /// Put a secret strictly isolated inside `(tenant_id, plugin_id, key)`.
    /// Rejects path/delimiter escapes so plugins cannot read or overwrite other plugins' secrets.
    pub fn put_scoped(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        plaintext: &str,
    ) -> Result<(), ApplicationVaultError> {
        let scoped = build_scoped_key(tenant_id, plugin_id, key)?;
        self.put(&scoped, plaintext)
    }

    pub fn get_scoped(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> Result<Option<String>, ApplicationVaultError> {
        let scoped = build_scoped_key(tenant_id, plugin_id, key)?;
        self.get(&scoped)
    }

    pub fn clear_scoped(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> Result<(), ApplicationVaultError> {
        let scoped = build_scoped_key(tenant_id, plugin_id, key)?;
        self.clear(&scoped)
    }

    /// List all stored record keys matching `prefix` in lexicographic order.
    ///
    /// Escapes SQL `LIKE` metacharacters (`\`, `%`, `_`) and double-checks
    /// `key.starts_with(prefix)` so wildcards in `prefix` never widen the result set.
    pub fn list_record_keys_with_prefix(
        &self,
        prefix: &str,
    ) -> Result<Vec<String>, ApplicationVaultError> {
        if prefix.chars().any(char::is_control) {
            return Err(ApplicationVaultError::InvalidKey);
        }
        let escaped = prefix
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("{escaped}%");
        let conn = self.connection()?;
        let mut stmt = conn
            .prepare(
                "SELECT record_key FROM application_vault_records
                 WHERE record_key LIKE ?1 ESCAPE '\\'
                 ORDER BY record_key ASC",
            )
            .map_err(|_| ApplicationVaultError::Unavailable)?;
        let rows = stmt
            .query_map(params![pattern], |row| row.get::<_, String>(0))
            .map_err(|_| ApplicationVaultError::Unavailable)?;
        let mut keys = Vec::new();
        for row in rows {
            let key = row.map_err(|_| ApplicationVaultError::Unavailable)?;
            if key.starts_with(prefix) {
                keys.push(key);
            }
        }
        Ok(keys)
    }

    fn encrypt(&self, record_key: &str, plaintext: &str) -> Result<String, ApplicationVaultError> {
        let cipher = Aes256Gcm::new_from_slice(&self.state.master_key)
            .map_err(|_| ApplicationVaultError::Unavailable)?;
        let mut nonce_bytes = [0_u8; NONCE_LENGTH];
        getrandom::getrandom(&mut nonce_bytes).map_err(|_| ApplicationVaultError::Unavailable)?;
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: record_key.as_bytes(),
                },
            )
            .map_err(|_| ApplicationVaultError::Unavailable)?;
        let mut encoded_record = Vec::with_capacity(NONCE_LENGTH + ciphertext.len());
        encoded_record.extend_from_slice(&nonce_bytes);
        encoded_record.extend_from_slice(&ciphertext);
        Ok(STANDARD_NO_PAD.encode(encoded_record))
    }

    fn decrypt(
        &self,
        record_key: &str,
        encrypted_value: &str,
    ) -> Result<String, ApplicationVaultError> {
        let encoded_record = STANDARD_NO_PAD
            .decode(encrypted_value)
            .map_err(|_| ApplicationVaultError::CorruptRecord)?;
        if encoded_record.len() <= NONCE_LENGTH {
            return Err(ApplicationVaultError::CorruptRecord);
        }
        let (nonce_bytes, ciphertext) = encoded_record.split_at(NONCE_LENGTH);
        let cipher = Aes256Gcm::new_from_slice(&self.state.master_key)
            .map_err(|_| ApplicationVaultError::Unavailable)?;
        let plaintext = cipher
            .decrypt(
                Nonce::from_slice(nonce_bytes),
                Payload {
                    msg: ciphertext,
                    aad: record_key.as_bytes(),
                },
            )
            .map_err(|_| ApplicationVaultError::CorruptRecord)?;
        String::from_utf8(plaintext).map_err(|_| ApplicationVaultError::CorruptRecord)
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>, ApplicationVaultError> {
        self.state
            .connection
            .lock()
            .map_err(|_| ApplicationVaultError::Unavailable)
    }

    #[cfg(test)]
    fn replace_encrypted_value_for_test(
        &self,
        record_key: &str,
        encrypted_value: &str,
    ) -> Result<(), ApplicationVaultError> {
        self.connection()?
            .execute(
                "UPDATE application_vault_records SET encrypted_value = ?2 WHERE record_key = ?1",
                params![record_key, encrypted_value],
            )
            .map_err(|_| ApplicationVaultError::Unavailable)?;
        Ok(())
    }

    #[cfg(test)]
    fn swap_encrypted_values_for_test(
        &self,
        first_key: &str,
        second_key: &str,
    ) -> Result<(), ApplicationVaultError> {
        let connection = self.connection()?;
        connection
            .execute(
                "UPDATE application_vault_records
                 SET encrypted_value = CASE record_key
                     WHEN ?1 THEN (SELECT encrypted_value FROM application_vault_records WHERE record_key = ?2)
                     WHEN ?2 THEN (SELECT encrypted_value FROM application_vault_records WHERE record_key = ?1)
                 END
                 WHERE record_key IN (?1, ?2)",
                params![first_key, second_key],
            )
            .map_err(|_| ApplicationVaultError::Unavailable)?;
        Ok(())
    }
}

fn build_scoped_key(
    tenant_id: &str,
    plugin_id: &str,
    key: &str,
) -> Result<String, ApplicationVaultError> {
    for seg in [tenant_id, plugin_id, key] {
        if seg.is_empty()
            || seg.contains(':')
            || seg.contains("..")
            || seg.contains('/')
            || seg.chars().any(char::is_control)
        {
            return Err(ApplicationVaultError::InvalidKey);
        }
    }
    let full = format!("tenant:{tenant_id}:plugin:{plugin_id}:{key}");
    validate_record_key(&full)?;
    Ok(full)
}

fn validate_record_key(record_key: &str) -> Result<(), ApplicationVaultError> {
    if record_key.is_empty()
        || record_key.len() > MAX_RECORD_KEY_LENGTH
        || record_key.chars().any(char::is_control)
    {
        return Err(ApplicationVaultError::InvalidKey);
    }
    Ok(())
}

fn load_or_create_master_key(
    master_key_path: &Path,
) -> Result<[u8; MASTER_KEY_LENGTH], ApplicationVaultError> {
    match File::open(master_key_path) {
        Ok(_) => read_master_key(master_key_path),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let mut master_key = [0_u8; MASTER_KEY_LENGTH];
            getrandom::getrandom(&mut master_key)
                .map_err(|_| ApplicationVaultError::Unavailable)?;
            match open_new_private_file(master_key_path) {
                Ok(mut file) => {
                    if file
                        .write_all(&master_key)
                        .and_then(|()| file.sync_all())
                        .is_err()
                    {
                        drop(file);
                        remove_new_private_file(master_key_path);
                        master_key.zeroize();
                        return Err(ApplicationVaultError::Unavailable);
                    }
                    if set_private_file_permissions(master_key_path).is_err() {
                        drop(file);
                        remove_new_private_file(master_key_path);
                        master_key.zeroize();
                        return Err(ApplicationVaultError::Unavailable);
                    }
                    drop(file);
                    if sync_parent_directory(master_key_path).is_err() {
                        remove_new_private_file(master_key_path);
                        master_key.zeroize();
                        return Err(ApplicationVaultError::Unavailable);
                    }
                    Ok(master_key)
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    master_key.zeroize();
                    read_master_key(master_key_path)
                }
                Err(_) => {
                    master_key.zeroize();
                    Err(ApplicationVaultError::Unavailable)
                }
            }
        }
        Err(_) => Err(ApplicationVaultError::Unavailable),
    }
}

fn ensure_private_database_file(path: &Path) -> Result<(), ApplicationVaultError> {
    let created = match open_new_private_file(path) {
        Ok(file) => {
            if file.sync_all().is_err() {
                drop(file);
                remove_new_private_file(path);
                return Err(ApplicationVaultError::Unavailable);
            }
            drop(file);
            true
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => false,
        Err(_) => return Err(ApplicationVaultError::Unavailable),
    };
    if set_private_file_permissions(path).is_err() {
        if created {
            remove_new_private_file(path);
        }
        return Err(ApplicationVaultError::Unavailable);
    }
    if created && sync_parent_directory(path).is_err() {
        remove_new_private_file(path);
        return Err(ApplicationVaultError::Unavailable);
    }
    Ok(())
}

fn open_new_private_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.mode(0o600);
    }
    options.open(path)
}

fn remove_new_private_file(path: &Path) {
    let _ = fs::remove_file(path);
    let _ = sync_parent_directory(path);
}

fn sync_parent_directory(path: &Path) -> Result<(), ApplicationVaultError> {
    let parent = path.parent().ok_or(ApplicationVaultError::Unavailable)?;
    match File::open(parent).and_then(|directory| directory.sync_all()) {
        Ok(()) => Ok(()),
        Err(error) if directory_sync_is_unsupported(&error) => Ok(()),
        Err(_) => Err(ApplicationVaultError::Unavailable),
    }
}

fn directory_sync_is_unsupported(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::InvalidInput | ErrorKind::Unsupported
    ) || (cfg!(windows) && error.kind() == ErrorKind::PermissionDenied)
}

fn read_master_key(path: &Path) -> Result<[u8; MASTER_KEY_LENGTH], ApplicationVaultError> {
    set_private_file_permissions(path)?;
    let mut bytes = Vec::new();
    if File::open(path)
        .and_then(|mut file| file.read_to_end(&mut bytes))
        .is_err()
    {
        bytes.zeroize();
        return Err(ApplicationVaultError::Unavailable);
    }
    if bytes.len() != MASTER_KEY_LENGTH {
        bytes.zeroize();
        return Err(ApplicationVaultError::Unavailable);
    }
    let mut master_key = [0_u8; MASTER_KEY_LENGTH];
    master_key.copy_from_slice(&bytes);
    bytes.zeroize();
    Ok(master_key)
}

fn set_private_directory_permissions(path: &Path) -> Result<(), ApplicationVaultError> {
    private_file_permissions::set_private_directory_permissions(path)
        .map_err(|_| ApplicationVaultError::Unavailable)
}

fn set_private_file_permissions(path: &Path) -> Result<(), ApplicationVaultError> {
    private_file_permissions::set_private_file_permissions(path)
        .map_err(|_| ApplicationVaultError::Unavailable)
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use super::{directory_sync_is_unsupported, ApplicationCredentialVault, ApplicationVaultError};

    fn test_root(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "agistack-application-vault-{name}-{}",
            uuid::Uuid::new_v4()
        ))
    }

    #[test]
    fn encrypted_records_survive_reopen_without_plaintext_in_database() {
        let root = test_root("reopen");
        let secret = "cloud-bearer-secret-that-must-not-appear-on-disk";
        let vault = ApplicationCredentialVault::open(&root).expect("open application vault");
        vault
            .put("trusted-session.v1", secret)
            .expect("store encrypted record");
        drop(vault);

        let database = fs::read(root.join("credential-vault/records.db"))
            .expect("read encrypted vault database");
        assert!(!database
            .windows(secret.len())
            .any(|window| window == secret.as_bytes()));

        let reopened = ApplicationCredentialVault::open(&root).expect("reopen application vault");
        assert_eq!(
            reopened
                .get("trusted-session.v1")
                .expect("load encrypted record"),
            Some(secret.to_string())
        );
        drop(reopened);
        fs::remove_dir_all(root).expect("remove application vault test root");
    }

    #[test]
    fn ciphertext_cannot_be_swapped_between_record_keys() {
        let root = test_root("aad");
        let vault = ApplicationCredentialVault::open(&root).expect("open application vault");
        vault.put("record-a", "secret-a").expect("store record a");
        vault.put("record-b", "secret-b").expect("store record b");
        vault
            .swap_encrypted_values_for_test("record-a", "record-b")
            .expect("swap encrypted test values");

        assert_eq!(
            vault.get("record-a"),
            Err(ApplicationVaultError::CorruptRecord)
        );
        assert_eq!(
            vault.get("record-a").expect("reload discarded record"),
            None
        );
        drop(vault);
        fs::remove_dir_all(root).expect("remove application vault test root");
    }

    #[test]
    fn corrupt_record_is_removed_after_detection() {
        let root = test_root("corrupt");
        let vault = ApplicationCredentialVault::open(&root).expect("open application vault");
        vault.put("record", "secret").expect("store record");
        vault
            .replace_encrypted_value_for_test("record", "not-valid-base64")
            .expect("corrupt encrypted test value");

        assert_eq!(
            vault.get("record"),
            Err(ApplicationVaultError::CorruptRecord)
        );
        assert_eq!(vault.get("record").expect("reload discarded record"), None);
        drop(vault);
        fs::remove_dir_all(root).expect("remove application vault test root");
    }

    #[test]
    fn clear_is_idempotent() {
        let root = test_root("clear");
        let vault = ApplicationCredentialVault::open(&root).expect("open application vault");
        vault.put("record", "secret").expect("store record");

        vault.clear("record").expect("clear stored record");
        vault.clear("record").expect("clear missing record");
        assert_eq!(vault.get("record").expect("load cleared record"), None);
        drop(vault);
        fs::remove_dir_all(root).expect("remove application vault test root");
    }

    #[cfg(unix)]
    #[test]
    fn vault_files_use_private_unix_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let root = test_root("permissions");
        let vault = ApplicationCredentialVault::open(&root).expect("open application vault");
        vault.put("record", "secret").expect("store record");

        let directory_mode = fs::metadata(root.join("credential-vault"))
            .expect("read vault directory metadata")
            .permissions()
            .mode()
            & 0o777;
        let key_mode = fs::metadata(root.join("credential-vault/master.key"))
            .expect("read vault key metadata")
            .permissions()
            .mode()
            & 0o777;
        let database_mode = fs::metadata(root.join("credential-vault/records.db"))
            .expect("read vault database metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(directory_mode, 0o700);
        assert_eq!(key_mode, 0o600);
        assert_eq!(database_mode, 0o600);
        fs::remove_dir_all(root).expect("remove application vault test root");
    }

    #[cfg(unix)]
    #[test]
    fn reopening_vault_repairs_existing_master_key_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let root = test_root("repair-master-key-permissions");
        let vault = ApplicationCredentialVault::open(&root).expect("create application vault");
        drop(vault);
        let master_key_path = root.join("credential-vault/master.key");
        fs::set_permissions(&master_key_path, fs::Permissions::from_mode(0o644))
            .expect("weaken fixture master key permissions");

        let reopened = ApplicationCredentialVault::open(&root).expect("reopen application vault");

        assert_eq!(
            fs::metadata(&master_key_path)
                .expect("read repaired master key metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        drop(reopened);
        fs::remove_dir_all(root).expect("remove application vault test root");
    }

    #[cfg(unix)]
    #[test]
    fn reopening_vault_repairs_existing_directory_and_database_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let root = test_root("repair-directory-database-permissions");
        let vault = ApplicationCredentialVault::open(&root).expect("create application vault");
        drop(vault);
        let vault_directory = root.join("credential-vault");
        let database_path = vault_directory.join("records.db");
        fs::set_permissions(&vault_directory, fs::Permissions::from_mode(0o755))
            .expect("weaken fixture vault directory permissions");
        fs::set_permissions(&database_path, fs::Permissions::from_mode(0o644))
            .expect("weaken fixture database permissions");

        let reopened = ApplicationCredentialVault::open(&root).expect("reopen application vault");

        assert_eq!(
            fs::metadata(&vault_directory)
                .expect("read repaired vault directory metadata")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&database_path)
                .expect("read repaired database metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        drop(reopened);
        fs::remove_dir_all(root).expect("remove application vault test root");
    }

    #[cfg(windows)]
    #[test]
    fn windows_vault_files_use_current_user_only_acl() {
        use crate::private_file_permissions::path_has_current_user_only_acl;

        let root = test_root("windows-permissions");
        let vault = ApplicationCredentialVault::open(&root).expect("open application vault");
        vault.put("record", "secret").expect("store record");

        assert!(
            path_has_current_user_only_acl(&root.join("credential-vault"), true)
                .expect("inspect vault directory ACL")
        );
        assert!(
            path_has_current_user_only_acl(&root.join("credential-vault/master.key"), false)
                .expect("inspect vault key ACL")
        );
        assert!(
            path_has_current_user_only_acl(&root.join("credential-vault/records.db"), false)
                .expect("inspect vault database ACL")
        );

        drop(vault);
        fs::remove_dir_all(root).expect("remove application vault test root");
    }

    #[cfg(windows)]
    #[test]
    fn opening_existing_windows_vault_repairs_current_user_acl() {
        use crate::private_file_permissions::path_has_current_user_only_acl;

        let root = test_root("windows-existing-permissions");
        let vault_directory = root.join("credential-vault");
        fs::create_dir_all(&vault_directory).expect("create existing vault directory");
        fs::write(
            vault_directory.join("master.key"),
            [7_u8; super::MASTER_KEY_LENGTH],
        )
        .expect("create existing master key");
        fs::File::create(vault_directory.join("records.db"))
            .expect("create existing vault database");

        let vault =
            ApplicationCredentialVault::open(&root).expect("open existing application vault");

        assert!(path_has_current_user_only_acl(&vault_directory, true)
            .expect("inspect existing vault directory ACL"));
        assert!(
            path_has_current_user_only_acl(&vault_directory.join("master.key"), false)
                .expect("inspect existing vault key ACL")
        );
        assert!(
            path_has_current_user_only_acl(&vault_directory.join("records.db"), false)
                .expect("inspect existing vault database ACL")
        );

        drop(vault);
        fs::remove_dir_all(root).expect("remove existing application vault test root");
    }

    #[test]
    fn directory_sync_ignores_only_explicitly_unsupported_errors() {
        assert!(directory_sync_is_unsupported(&std::io::Error::from(
            std::io::ErrorKind::InvalidInput
        )));
        assert!(directory_sync_is_unsupported(&std::io::Error::from(
            std::io::ErrorKind::Unsupported
        )));
        assert_eq!(
            directory_sync_is_unsupported(&std::io::Error::from(
                std::io::ErrorKind::PermissionDenied
            )),
            cfg!(windows)
        );
        assert!(!directory_sync_is_unsupported(&std::io::Error::other(
            "unexpected directory sync failure"
        )));
    }

    #[test]
    fn list_record_keys_with_prefix_escapes_sql_wildcards_and_filters_strictly() {
        let root = test_root("prefix-list");
        let vault = ApplicationCredentialVault::open(&root).expect("open vault");
        vault.put("provider:openai:api_key", "sk-1").unwrap();
        vault.put("provider:deep_seek:api_key", "sk-2").unwrap();
        vault.put("provider:100%:api_key", "sk-3").unwrap();
        vault.put("other:openai:api_key", "sk-4").unwrap();

        let all_providers = vault.list_record_keys_with_prefix("provider:").unwrap();
        assert_eq!(
            all_providers,
            vec![
                "provider:100%:api_key",
                "provider:deep_seek:api_key",
                "provider:openai:api_key",
            ]
        );
        // Underscore and percent in prefix must match literally, not as SQL LIKE wildcards.
        assert_eq!(
            vault
                .list_record_keys_with_prefix("provider:deep_")
                .unwrap(),
            vec!["provider:deep_seek:api_key"]
        );
        assert_eq!(
            vault.list_record_keys_with_prefix("provider:100%").unwrap(),
            vec!["provider:100%:api_key"]
        );
        assert!(vault
            .list_record_keys_with_prefix("provider:deepX")
            .unwrap()
            .is_empty());

        drop(vault);
        fs::remove_dir_all(root).expect("remove test root");
    }
}
