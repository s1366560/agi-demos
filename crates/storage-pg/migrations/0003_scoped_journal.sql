CREATE TABLE plugin_journal_state (
    plugin_id TEXT NOT NULL, tenant TEXT NOT NULL, owner TEXT NOT NULL,
    rev BIGINT NOT NULL, due BIGINT, body TEXT NOT NULL,
    PRIMARY KEY (plugin_id, tenant, owner)
);
CREATE INDEX plugin_journal_due ON plugin_journal_state(plugin_id, due, tenant, owner);
CREATE TABLE plugin_journal_entries (
    plugin_id TEXT NOT NULL, tenant TEXT NOT NULL, owner TEXT NOT NULL,
    category TEXT NOT NULL, seq BIGINT NOT NULL, channel TEXT NOT NULL,
    item TEXT NOT NULL, body TEXT NOT NULL,
    PRIMARY KEY (plugin_id, tenant, owner, category, seq)
);
CREATE INDEX plugin_journal_channel
  ON plugin_journal_entries(plugin_id, tenant, owner, category, channel, seq);
CREATE INDEX plugin_journal_item
  ON plugin_journal_entries(plugin_id, tenant, owner, category, item, seq);

-- SQLx serializes schema changes. Lock out older writers before copying.
CREATE FUNCTION reject_obsolete_journal_write() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'legacy journal is read-only after migration';
END
$$;
DO $$
BEGIN
    IF to_regclass(format('%I.bot_accounts_v1',current_schema())) IS NOT NULL THEN
        LOCK TABLE bot_accounts_v1 IN ACCESS EXCLUSIVE MODE;
        INSERT INTO plugin_journal_state(plugin_id, tenant, owner, rev, due, body)
            SELECT 'agistack.bot', tenant, owner, rev, due, body FROM bot_accounts_v1;
        CREATE TRIGGER bot_accounts_retired BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON bot_accounts_v1
            FOR EACH STATEMENT EXECUTE FUNCTION reject_obsolete_journal_write();
    END IF;
    IF to_regclass(format('%I.bot_journal_v2',current_schema())) IS NOT NULL THEN
        LOCK TABLE bot_journal_v2 IN ACCESS EXCLUSIVE MODE;
        INSERT INTO plugin_journal_entries(plugin_id, tenant, owner, category, seq, channel, item, body)
            SELECT 'agistack.bot', tenant, owner, category, seq, channel, item, body FROM bot_journal_v2;
        CREATE TRIGGER bot_journal_retired BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON bot_journal_v2
            FOR EACH STATEMENT EXECUTE FUNCTION reject_obsolete_journal_write();
    END IF;
END
$$;
