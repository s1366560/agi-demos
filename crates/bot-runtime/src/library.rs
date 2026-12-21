use super::*;
use sha2::{Digest, Sha256};

mod references;
pub(super) use references::{offer_read, offered, shrink, Selection};

fn decode<T: serde::de::DeserializeOwned>(row: &str) -> Result<T> {
    serde_json::from_str(row).map_err(|_| "corrupt journal record".into())
}
fn channel_id(channel: &str) -> Result<&str> {
    channel
        .strip_prefix("bot:")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "materials require a private Bot".to_string())
}
fn public_url(raw: &str) -> Result<String> {
    let mut url = url::Url::parse(raw).map_err(|_| "invalid URL")?;
    if raw.len() > 2048
        || url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.domain().is_none()
    {
        return Err("use public HTTPS without credentials or custom ports".into());
    }
    url.set_fragment(None);
    Ok(url.to_string())
}

impl Runtime {
    pub async fn history(
        &self,
        key: &Owner,
        channel: &str,
        task: &str,
        before: i64,
    ) -> Result<Vec<BotEnvelope>> {
        if channel.is_empty() && task.is_empty() {
            return Err("missing conversation or task".into());
        }
        // A first read may have to migrate a v1 account before paging.
        self.store.read(key).await?;
        self.store
            .page(key, "event", channel, task, before, 50)
            .await?
            .iter()
            .rev()
            .map(|s| decode(s))
            .collect()
    }
    /// Read-only terminal summaries, independent of the hot scheduling window.
    pub async fn task_history(
        &self,
        key: &Owner,
        channel: &str,
        before: i64,
    ) -> Result<Vec<BotRun>> {
        if channel.is_empty() {
            return Err("invalid task history".into());
        }
        self.task_page(key, channel, before).await
    }

    /// An explicit account-wide query. Missing channel parameters on older
    /// clients must never silently broaden a single-conversation request.
    pub async fn all_task_history(&self, key: &Owner, before: i64) -> Result<Vec<BotRun>> {
        self.task_page(key, "", before).await
    }

    async fn task_page(&self, key: &Owner, channel: &str, before: i64) -> Result<Vec<BotRun>> {
        if before < 0 {
            return Err("invalid task history".into());
        }
        self.store.read(key).await?;
        self.store
            .journal_rows(
                key,
                agistack_runtime::journal::JournalQuery {
                    category: "summary".into(),
                    channel: channel.into(),
                    through: if before > 0 { before - 1 } else { i64::MAX },
                    reverse: true,
                    limit: 20,
                    ..Default::default()
                },
            )
            .await?
            .into_iter()
            .map(|entry| {
                Ok(BotRun {
                    seq: entry.seq,
                    task: decode(&entry.body)?,
                })
            })
            .collect()
    }

    /// Advance the synchronization cursor without changing the task revision,
    /// invalidating an approval or publishing another terminal summary.
    pub(crate) async fn read_activity(&self, key: &Owner, id: &str, revision: i64) -> Result<()> {
        self.store
            .update_for(key, None, Some(id), |a| {
                let current = a.jobs.get(id).ok_or("task not found")?;
                if current.task.control == Some(true) || current.task.revision != Some(revision) {
                    return Err("stale task revision".into());
                }
                // Renderers retain more finished tasks than the scheduler.
                // Rehydrate the exact revision above and keep a bounded
                // window of archived reads without dropping live decisions.
                if a.activity_reads.insert(id.into(), revision) != Some(revision) {
                    if a.activity_reads.len() > 256 {
                        let oldest = a
                            .activity_reads
                            .iter()
                            .filter(|(task, _)| !a.jobs.contains_key(*task))
                            .min_by_key(|(_, seq)| **seq)
                            .map(|(task, _)| task.clone());
                        if let Some(task) = oldest {
                            a.activity_reads.remove(&task);
                        }
                    }
                    a.tick();
                }
                Ok(())
            })
            .await
    }

    pub async fn routine_history(
        &self,
        key: &Owner,
        routine: &str,
        before: i64,
    ) -> Result<Vec<BotRun>> {
        if routine.is_empty() {
            return Err("missing routine".into());
        }
        self.store.read(key).await?;
        self.store
            .page(key, "run", "", routine, before, 20)
            .await?
            .iter()
            .map(|s| decode(s))
            .collect()
    }
    pub async fn deliveries(
        &self,
        key: &Owner,
        channel: &str,
        before: i64,
    ) -> Result<Vec<BotEnvelope>> {
        if channel.is_empty() {
            return Err("missing conversation".into());
        }
        self.store.read(key).await?;
        self.store
            .page(key, "delivery", channel, "", before, 20)
            .await?
            .iter()
            .map(|s| decode(s))
            .collect()
    }
    pub async fn materials(
        &self,
        key: &Owner,
        channel: &str,
        before: i64,
    ) -> Result<Vec<BotMaterial>> {
        channel_id(channel)?;
        self.store
            .page(key, "metadata", channel, "", before, 20)
            .await?
            .iter()
            .map(|s| decode(s))
            .collect()
    }
    pub async fn material(
        &self,
        key: &Owner,
        channel: &str,
        item: &str,
        version: u32,
    ) -> Result<BotMaterial> {
        channel_id(channel)?;
        if item.is_empty() {
            return Err("missing material id".into());
        }
        let record = if version == 0 {
            item.to_string()
        } else {
            format!("{item}/{version}")
        };
        let cat = if version == 0 { "metadata" } else { "material" };
        let row = self
            .store
            .page(key, cat, channel, &record, 0, 1)
            .await?
            .pop()
            .ok_or("material unavailable")?;
        let m: BotMaterial = decode(&row)?;
        if version > 0 {
            return Ok(m);
        }
        let row = self
            .store
            .page(
                key,
                "material",
                channel,
                &format!("{item}/{}", m.version),
                0,
                1,
            )
            .await?
            .pop()
            .ok_or("material unavailable")?;
        decode(&row)
    }
    pub async fn save_material(
        &self,
        c: &Caller,
        mut req: BotMaterialInput,
    ) -> Result<BotMaterial> {
        let key = &c.owner;
        let channel = req.conversation_id.clone();
        let bot_id = channel_id(&channel)?;
        let a = self.store.read(key).await?;
        let b = a.active(bot_id)?;
        let mut doc = if let Some(ref refresh) = req.refresh_id {
            let old = self.material(key, &channel, refresh, 0).await?;
            if old.kind != "link" {
                return Err("refresh requires a link".into());
            }
            old
        } else {
            if !matches!(req.kind.as_str(), "link" | "page" | "file") {
                return Err("invalid material type".into());
            }
            BotMaterial {
                id: id(),
                conversation_id: channel.clone(),
                kind: req.kind.clone(),
                title: req.title.trim().to_string(),
                source: if req.kind == "link" {
                    public_url(&req.source)?
                } else {
                    String::new()
                },
                ..Default::default()
            }
        };
        if doc.kind == "link" {
            if b.allow_public_links != Some(true) {
                return Err("public link imports are disabled".into());
            }
            let response = self
                .ports
                .request(c, "tools.invoke.bot_reference", json!({"url":doc.source}))
                .await?;
            req.content = response["body"]
                .as_str()
                .ok_or("missing page content")?
                .to_owned();
            if doc.title.is_empty() {
                doc.title = clip(&doc.source, 120);
            }
        }
        doc.content = req.content;
        doc.version = doc.version.checked_add(1).ok_or("too many versions")?;
        doc.created_at = now();
        let saved = self
            .store
            .update(key, |state| {
                let current = state.active(bot_id)?;
                if current.version != b.version {
                    return Err("Bot version conflict".into());
                }
                if doc.version > 1
                    && state.material_versions.get(&doc.id).copied() != Some(doc.version - 1)
                {
                    return Err("material version conflict".into());
                }
                state.append_material(doc.clone())
            })
            .await?;
        self.ports.changed(c, saved.seq).await;
        Ok(saved)
    }
}

impl Account {
    fn append_material(&mut self, mut m: BotMaterial) -> Result<BotMaterial> {
        if m.title.trim().is_empty()
            || m.title.len() > 512
            || m.title.chars().any(char::is_control)
            || m.content.trim().is_empty()
            || m.content.len() > 128 * 1024
            || m.content.contains('\0')
        {
            return Err("expected a title and UTF-8 text up to 128 KiB".into());
        }
        m.digest = format!("{:x}", Sha256::digest(m.content.as_bytes()));
        m.excerpt = clip(m.content.trim(), 240);
        if m.kind == "link" {
            self.material_versions.insert(m.id.clone(), m.version);
        }
        m.seq = self.tick();
        let row = |category, item, doc: &BotMaterial| -> Result<store::Entry> {
            Ok(store::Entry {
                category,
                item,
                channel: doc.conversation_id.clone(),
                seq: doc.seq,
                body: serde_json::to_string(doc).map_err(|_| "invalid snapshot")?,
            })
        };
        self.additions
            .push(row("material", format!("{}/{}", m.id, m.version), &m)?);
        let mut meta = m.clone();
        meta.content.clear();
        self.additions
            .push(row("metadata", meta.id.clone(), &meta)?);
        Ok(m)
    }
    // A virtual artifact has no path or file-system capability. Only the
    // private coordinator may publish one when committing a verified answer.
    pub(super) fn store_artifact(&mut self, j: &Job, artifact: &Value) -> Result<()> {
        if j.depth != 0
            || j.task.control == Some(true)
            || j.task.routine_id.is_some()
            || j.task.conversation_id != bot(&j.config.id)
        {
            return Err("artifact requires a private Bot task".into());
        }
        let kind = artifact["kind"].as_str().ok_or("invalid artifact kind")?;
        if !matches!(kind, "page" | "file") {
            return Err("invalid artifact kind".into());
        }
        let title = artifact["title"].as_str().ok_or("missing title")?.trim();
        if title.contains(['/', '\\']) || matches!(title, "." | "..") {
            return Err("invalid artifact title".into());
        }
        self.append_material(BotMaterial {
            id: id(),
            version: 1,
            conversation_id: j.task.conversation_id.clone(),
            title: title.to_owned(),
            kind: kind.to_owned(),
            content: artifact["content"]
                .as_str()
                .ok_or("missing content")?
                .to_owned(),
            source: format!("task:{}", j.task.task_id),
            created_at: now(),
            ..Default::default()
        })?;
        Ok(())
    }
}
