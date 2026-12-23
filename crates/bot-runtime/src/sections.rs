//! Sidebar section management, orphan section cleanup, and primary Main Bot exclusion.
use super::*;
use std::collections::BTreeSet;

const MAX_SECTIONS: usize = 64;
const MAX_SECTION_NAME: usize = 48;

fn parse_name(name: Option<&str>) -> Result<String> {
    let trimmed = name.map(str::trim).unwrap_or_default();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_SECTION_NAME {
        return Err("invalid section name".into());
    }
    Ok(trimmed.to_owned())
}

fn parse_color(color: Option<&str>) -> Result<Option<String>> {
    match color.map(str::trim) {
        None | Some("") => Ok(None),
        Some(c) if roles::valid_color(c) => Ok(Some(c.to_owned())),
        Some(_) => Err("invalid color".into()),
    }
}

impl Account {
    pub(super) fn clean_sections(&mut self) {
        let valid: BTreeSet<String> = self.sections.iter().map(|s| s.id.clone()).collect();
        let primary_main = self.primary_main_bot_id().map(str::to_owned);
        for bot in self.bots.values_mut() {
            if primary_main.as_deref() == Some(bot.id.as_str())
                || bot
                    .section_id
                    .as_deref()
                    .is_some_and(|sid| sid.is_empty() || !valid.contains(sid))
            {
                bot.section_id = None;
            }
        }
        for room in self.rooms.values_mut() {
            if room
                .section_id
                .as_deref()
                .is_some_and(|sid| sid.is_empty() || !valid.contains(sid))
            {
                room.section_id = None;
            }
        }
    }

    pub(super) fn mutate_section(&mut self, cmd: BotSectionCommand) -> Result<Vec<BotSection>> {
        match cmd.action {
            BotSectionAction::Create => {
                if self.sections.len() >= MAX_SECTIONS {
                    return Err("section limit reached".into());
                }
                let name = parse_name(cmd.name.as_deref())?;
                let color = parse_color(cmd.color.as_deref())?;
                let section_id = match cmd.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(custom) => {
                        if custom.len() > 64 || self.sections.iter().any(|s| s.id == custom) {
                            return Err("section already exists".into());
                        }
                        custom.to_owned()
                    }
                    None => id(),
                };
                let order = cmd.order.unwrap_or_else(|| {
                    self.sections
                        .iter()
                        .map(|s| s.order)
                        .max()
                        .map_or(0, |m| m.saturating_add(1))
                });
                self.sections.push(BotSection {
                    id: section_id,
                    name,
                    collapsed: cmd.collapsed.unwrap_or(false),
                    color,
                    order,
                });
                self.sections
                    .sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
            }
            BotSectionAction::Rename => {
                let target = cmd
                    .id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or("missing section id")?;
                let name = parse_name(cmd.name.as_deref())?;
                let sec = self
                    .sections
                    .iter_mut()
                    .find(|s| s.id == target)
                    .ok_or("unknown section")?;
                sec.name = name;
            }
            BotSectionAction::Recolor => {
                let target = cmd
                    .id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or("missing section id")?;
                let color = parse_color(cmd.color.as_deref())?;
                let sec = self
                    .sections
                    .iter_mut()
                    .find(|s| s.id == target)
                    .ok_or("unknown section")?;
                sec.color = color;
            }
            BotSectionAction::Collapse => {
                let target = cmd
                    .id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or("missing section id")?;
                let sec = self
                    .sections
                    .iter_mut()
                    .find(|s| s.id == target)
                    .ok_or("unknown section")?;
                sec.collapsed = cmd.collapsed.unwrap_or(!sec.collapsed);
            }
            BotSectionAction::Reorder => {
                if let Some(ids) = cmd.section_ids.as_ref().filter(|v| !v.is_empty()) {
                    let mut seen = BTreeSet::new();
                    for sid in ids {
                        if !seen.insert(sid.as_str()) || !self.sections.iter().any(|s| s.id == *sid)
                        {
                            return Err("invalid section order".into());
                        }
                    }
                    let mut next_order = 0i32;
                    for sid in ids {
                        if let Some(sec) = self.sections.iter_mut().find(|s| s.id == *sid) {
                            sec.order = next_order;
                            next_order += 1;
                        }
                    }
                    self.sections
                        .sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
                    for (idx, sec) in self.sections.iter_mut().enumerate() {
                        sec.order = idx as i32;
                    }
                } else if let (Some(target), Some(order)) =
                    (cmd.id.as_deref().filter(|s| !s.is_empty()), cmd.order)
                {
                    let sec = self
                        .sections
                        .iter_mut()
                        .find(|s| s.id == target)
                        .ok_or("unknown section")?;
                    sec.order = order;
                    self.sections
                        .sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
                } else {
                    return Err("missing section order".into());
                }
            }
            BotSectionAction::Dissolve => {
                let target = cmd
                    .id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or("missing section id")?;
                let before = self.sections.len();
                self.sections.retain(|s| s.id != target);
                if self.sections.len() == before {
                    return Err("unknown section".into());
                }
                self.clean_sections();
            }
        }
        self.tick();
        Ok(self.sections.clone())
    }
}

impl Runtime {
    pub async fn mutate_section(
        &self,
        owner: &Owner,
        cmd: BotSectionCommand,
    ) -> Result<Vec<BotSection>> {
        let sections = self
            .store
            .update(owner, |a| a.mutate_section(cmd.clone()))
            .await?;
        self.notify.notify_one();
        Ok(sections)
    }
}
