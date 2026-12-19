-- Old hosts do not supply JournalBatch.policy_admission. Serialize their
-- first signed checkpoint with lifecycle changes in the database itself.
-- An unscoped legacy claim conflicts with retirement in *any* project; a
-- projectless retirement conflicts with claims in *every* project.
CREATE FUNCTION workflow_policy_lock_key(namespace text, digest text, scope text, project text)
RETURNS bigint LANGUAGE sql STABLE AS $$
    SELECT hashtextextended(jsonb_build_array(namespace, 'workflow.run.v1', digest, scope, project)::text, 0)
$$;

CREATE FUNCTION serialize_workflow_retirement() RETURNS trigger
LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
DECLARE
    key_parts jsonb := substring(NEW.plugin_id FROM 9)::jsonb;
    project text := key_parts->>1;
    digest text := key_parts->>2;
BEGIN
    -- The lifecycle transaction must recheck references in a new statement
    -- after writing the fences, so that it sees a competing writer's commit.
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'workflow policy transition requires read committed';
    END IF;
    PERFORM pg_advisory_xact_lock(workflow_policy_lock_key(TG_TABLE_SCHEMA, digest, 'legacy', NULL));
    IF project IS NULL THEN
        PERFORM pg_advisory_xact_lock(workflow_policy_lock_key(TG_TABLE_SCHEMA, digest, 'all', NULL));
    ELSE
        PERFORM pg_advisory_xact_lock(workflow_policy_lock_key(TG_TABLE_SCHEMA, digest, 'project', project));
    END IF;
    RETURN NEW;
END
$$;

-- AFTER gives legacy UPSERT and new SELECT FOR UPDATE + UPDATE the same
-- lock order: policy row first, advisory lock second. Both are held until
-- after the fresh read of active references by the lifecycle transaction.
CREATE TRIGGER serialize_workflow_retirement
    AFTER INSERT OR UPDATE ON plugin_journal_state
    FOR EACH ROW WHEN (
        NEW.tenant = '' AND NEW.owner = '' AND NEW.body <> 'open'
        AND NEW.plugin_id LIKE ':policy:["agistack.workflows",%'
    ) EXECUTE FUNCTION serialize_workflow_retirement();

CREATE FUNCTION check_workflow_admission() RETURNS trigger
LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
DECLARE
    entry jsonb := NEW.body::jsonb;
    project text := entry->>'project';
    digest text := entry->'checkpoint'->>'artifact';
    prior jsonb;
    prior_item text;
    global_key text;
    scoped_key text;
    denied boolean;
BEGIN
    IF NEW.channel = '' OR entry->>'run_id' IS DISTINCT FROM NEW.channel
       OR NOT (entry ? 'checkpoint')
       OR (entry ? 'project' AND (jsonb_typeof(entry->'project') <> 'string' OR project = ''))
    THEN
        RAISE EXCEPTION 'invalid workflow checkpoint';
    END IF;

    -- An unscoped entry would become the latest record in every project's
    -- retention query. Never let it replace a project-bound run. Distinct
    -- explicit projects may legitimately reuse a channel under the same owner.
    SELECT j.body::jsonb, j.item INTO prior, prior_item
    FROM plugin_journal_entries j
    WHERE j.plugin_id = NEW.plugin_id AND j.tenant = NEW.tenant AND j.owner = NEW.owner
      AND j.category = NEW.category AND j.channel = NEW.channel
      AND (project IS NULL OR j.body::jsonb->>'project' = project
           -- Once a scoped continuation supersedes an older unscoped
           -- checkpoint, it must not authorize a new run in another project.
           OR (j.body::jsonb->>'project' IS NULL AND NOT EXISTS (
               SELECT 1 FROM plugin_journal_entries newer
               WHERE newer.plugin_id = j.plugin_id AND newer.tenant = j.tenant
                 AND newer.owner = j.owner AND newer.category = j.category
                 AND newer.channel = j.channel AND newer.seq > j.seq
           )))
    ORDER BY j.seq DESC LIMIT 1;
    IF prior IS NOT NULL THEN
        IF (project IS NULL AND prior->>'project' IS NOT NULL)
           OR prior_item <> NEW.item
           OR prior->'checkpoint'->>'artifact' IS DISTINCT FROM digest
           OR prior->'checkpoint'->>'binding' IS DISTINCT FROM entry->'checkpoint'->>'binding'
        THEN
            RAISE EXCEPTION 'workflow checkpoint identity changed';
        END IF;
        IF prior->>'status' IN ('running','awaiting_approval','resumable') THEN
            -- This run already pins its policy. Never stall its completion
            -- behind a concurrent retirement that must check that same pin.
            RETURN NEW;
        END IF;
    END IF;
    IF entry->'checkpoint' = 'null'::jsonb THEN
        RETURN NEW;
    END IF;
    IF jsonb_typeof(entry->'checkpoint'->'artifact') IS DISTINCT FROM 'string' OR digest = '' THEN
        RAISE EXCEPTION 'invalid workflow policy';
    END IF;
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'workflow policy admission requires read committed';
    END IF;

    -- A new writer may already hold FOR SHARE on its policy row. Never wait
    -- in reverse order behind a lifecycle transaction trying to update it.
    -- A failed try-lock aborts the entire owner CAS before any dispatch.
    IF project IS NULL THEN
        IF NOT pg_try_advisory_xact_lock_shared(workflow_policy_lock_key(TG_TABLE_SCHEMA, digest, 'legacy', NULL)) THEN
            RAISE EXCEPTION 'workflow policy changing';
        END IF;
        SELECT EXISTS (
            SELECT 1 FROM plugin_journal_state s
            WHERE s.tenant = '' AND s.owner = '' AND s.body <> 'open'
              AND CASE WHEN s.plugin_id LIKE ':policy:["agistack.workflows",%'
                       THEN substring(s.plugin_id FROM 9)::jsonb->>2 = digest
                       ELSE false END
        ) INTO denied;
    ELSE
        IF NOT pg_try_advisory_xact_lock_shared(workflow_policy_lock_key(TG_TABLE_SCHEMA, digest, 'all', NULL))
           OR NOT pg_try_advisory_xact_lock_shared(workflow_policy_lock_key(TG_TABLE_SCHEMA, digest, 'project', project))
        THEN
            RAISE EXCEPTION 'workflow policy changing';
        END IF;
        -- Match the compact serde_json array encoded by PgJournal::policy_key.
        global_key := ':policy:["agistack.workflows",null,' || to_json(digest)::text || ']';
        scoped_key := ':policy:["agistack.workflows",' || to_json(project)::text || ',' || to_json(digest)::text || ']';
        SELECT EXISTS (
            SELECT 1 FROM plugin_journal_state s
            WHERE s.plugin_id IN (global_key, scoped_key) AND s.tenant = '' AND s.owner = '' AND s.body <> 'open'
        ) INTO denied;
    END IF;
    IF denied THEN
        RAISE EXCEPTION 'workflow policy admission closed';
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER check_workflow_admission
    BEFORE INSERT ON plugin_journal_entries
    FOR EACH ROW WHEN (NEW.plugin_id = 'agistack.workflows' AND NEW.category = 'workflow.run.v1')
    EXECUTE FUNCTION check_workflow_admission();
