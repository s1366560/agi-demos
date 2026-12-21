//! Import an explicitly assigned v1 definition, without transferring executable
//! settings, granting tools or re-playing old messages. Never overwrite edits.
use super::*;
use sha2::{Digest, Sha256};

impl Runtime {
    pub async fn import_legacy_bot(
        &self,
        owner: &Owner,
        source_id: &str,
        name: &str,
        instructions: &str,
    ) -> Result<BotDefinition> {
        if source_id.is_empty()
            || name.trim().is_empty()
            || name.len() > 256
            || instructions.len() > 262144
        {
            return Err("invalid legacy definition".into());
        }
        let id = format!("legacy-{:x}", Sha256::digest(source_id.as_bytes()));
        self.store
            .update(owner, |account| {
                if let Some(existing) = account.bots.get(&id) {
                    return Ok(existing.clone());
                }
                let bot = BotDefinition {
                    id: id.clone(),
                    version: 1,
                    name: name.trim().to_owned(),
                    instructions: instructions.to_owned(),
                    autonomous: Some(true),
                    disabled: true,
                    ..BotDefinition::default()
                };
                account.bots.insert(id.clone(), bot.clone());
                account.tick();
                Ok(bot)
            })
            .await
    }
}
