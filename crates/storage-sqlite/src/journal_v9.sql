-- Older schedulers parked remote approval cards without a wake-up. Schedule
-- a status check once, preserving the original job, revision and approval.
UPDATE plugin_journal_state
SET due = 0
WHERE plugin_id = 'agistack.bot' AND due IS NULL AND body LIKE '%"waiting_approval"%'
  AND EXISTS (
    SELECT 1 FROM json_each(CASE WHEN json_valid(body) THEN body ELSE '{}' END, '$.jobs') j
    WHERE CASE WHEN j.type = 'object' THEN
        (j.value ->> '$.phase' = 'Idle' OR j.value ->> '$.phase.Bridge' = 'poll')
        AND j.value ->> '$.task.state' = 'waiting_approval'
        AND (j.value ->> '$.task.target' GLOB 'acp:*' OR j.value ->> '$.task.target' GLOB 'agent:*')
        AND j.value ->> '$.task.changes' IS NULL
    END
  );
PRAGMA user_version = 9;
