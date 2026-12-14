-- Older schedulers parked remote approval cards without a wake-up. Schedule
-- a status check once, preserving the original job, revision and approval.
DO $$
DECLARE
    account RECORD;
    jobs JSONB;
BEGIN
    FOR account IN
        SELECT tenant, owner, body FROM plugin_journal_state
        WHERE plugin_id = 'agistack.bot' AND due IS NULL AND body LIKE '%"waiting_approval"%'
        FOR UPDATE
    LOOP
        BEGIN
            jobs := account.body::jsonb -> 'jobs';
        EXCEPTION WHEN data_exception THEN
            -- Keep unparseable legacy bodies intact.
            CONTINUE;
        END;
        IF jsonb_typeof(jobs) IS DISTINCT FROM 'object' THEN
            CONTINUE;
        END IF;
        IF EXISTS (
            SELECT 1 FROM jsonb_each(jobs) j
            WHERE (j.value ->> 'phase' = 'Idle' OR j.value #>> '{phase,Bridge}' = 'poll')
              AND j.value #>> '{task,state}' = 'waiting_approval'
              AND (j.value #>> '{task,target}' LIKE 'acp:%' OR j.value #>> '{task,target}' LIKE 'agent:%')
              AND j.value #>> '{task,changes}' IS NULL
        ) THEN
            UPDATE plugin_journal_state SET due = 0
            WHERE plugin_id = 'agistack.bot' AND tenant = account.tenant AND owner = account.owner
              AND due IS NULL;
        END IF;
    END LOOP;
END
$$;
