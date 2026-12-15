//! A private, request-scoped restriction on a pre-existing Docker grant.
use super::*;
use std::collections::BTreeSet;

dto!(BotAcpPaths {
    pub bot_id: String, pub target: String,
    pub paths: Vec<String>, pub editable: Vec<String>, pub create: Vec<String>,
});

dto!(BotAcpFile {
    pub path: String, pub size: u32, pub version: String,
});

dto!(BotAcpSelection {
    pub request: BotAcpPaths, pub bot_version: u32, pub binding: String,
    pub workspace: String, pub allow_network: bool, pub files: Vec<BotAcpFile>,
});

impl BotAcpPaths {
    pub fn valid(&self, changes: bool) -> bool {
        let count = self.paths.len().saturating_add(self.create.len());
        if !(1..=256).contains(&count)
            || self.editable.len() > self.paths.len()
            || !(changes || self.editable.is_empty() && self.create.is_empty())
        {
            return false;
        }
        let mut names = BTreeSet::new();
        let mut total = 0;
        for p in self.paths.iter().chain(&self.create) {
            total += p.len();
            if p.len() > 4096
                || total > 32_768
                || p.contains(['\\', ':'])
                || p.chars().any(char::is_control)
                || p.split('/').any(|s| s.is_empty() || s.starts_with('.'))
                || !names.insert(p)
            {
                return false;
            }
        }
        let mut edits = BTreeSet::new();
        self.editable
            .iter()
            .all(|p| self.paths.contains(p) && edits.insert(p))
    }
}
