-- Earlier lifecycle writers used unconditional UPSERT. A pending release
-- belongs to the intent which fenced it, even after the host disconnects.
CREATE FUNCTION guard_prepared_policy() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.body = 'retired' OR TG_OP = 'DELETE'
       OR current_setting('agistack.policy_nonce', true)
           IS DISTINCT FROM split_part(OLD.body, ':', 2)
       OR NEW.body NOT IN ('open', 'retired') THEN
        RAISE EXCEPTION 'unresolved policy publication';
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER guard_prepared_policy
BEFORE UPDATE OR DELETE ON plugin_journal_state
FOR EACH ROW WHEN (
    OLD.plugin_id LIKE ':policy:%' AND OLD.tenant = '' AND OLD.owner = ''
    AND OLD.body LIKE 'pending:%'
) EXECUTE FUNCTION guard_prepared_policy();

-- A delayed legacy UPSERT must not reopen an already settled retirement.
-- Reinstalling the signed package now goes through retired -> pending -> open.
CREATE TRIGGER guard_retired_workflow_policy
BEFORE UPDATE ON plugin_journal_state
FOR EACH ROW WHEN (
    OLD.plugin_id LIKE ':policy:["agistack.workflows",%' AND OLD.tenant = '' AND OLD.owner = ''
    AND OLD.body = 'retired' AND NEW.body = 'open'
) EXECUTE FUNCTION guard_prepared_policy();
