use super::Store;
pub fn open(path: &std::path::Path) -> Result<Store, String> {
    use agistack_storage_sqlite::SqliteStore;
    let db = if path == std::path::Path::new(":memory:") {
        SqliteStore::open_in_memory()
    } else {
        SqliteStore::open(path)
    }
    .map_err(|e| e.to_string())?;
    Ok(Store::new(agistack_runtime::journal::ScopedJournal::owned(
        "agistack.bot",
        std::sync::Arc::new(db.journal()),
    )))
}
