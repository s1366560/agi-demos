use super::ScheduleDto;
use agistack_core::ports::ScheduledTriggerInfo;

impl From<ScheduledTriggerInfo> for ScheduleDto {
    fn from(s: ScheduledTriggerInfo) -> Self {
        Self {
            id: s.id,
            title: s.title,
            kind: s.kind,
            next_fire_at_ms: s.next_fire_at_ms,
            active: s.active,
        }
    }
}
