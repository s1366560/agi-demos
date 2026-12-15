use super::Store;
pub async fn open(url: &str) -> Result<Store, String> {
    let db = agistack_storage_pg::PgStore::connect(url, 5)
        .await
        .map_err(|e| e.to_string())?;
    db.migrate().await.map_err(|e| e.to_string())?;
    Ok(Store::new(agistack_runtime::journal::ScopedJournal::owned(
        "agistack.bot",
        std::sync::Arc::new(db.journal()),
    )))
}
