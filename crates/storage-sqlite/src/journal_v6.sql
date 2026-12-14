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
