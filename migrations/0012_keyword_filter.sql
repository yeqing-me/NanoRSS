-- Per-feed keyword filter (docs/design.md §4.4) and the entries it hid.
ALTER TABLE feeds ADD COLUMN filter_enabled INTEGER NOT NULL DEFAULT 0;
ALTER TABLE feeds ADD COLUMN filter_rules TEXT NOT NULL DEFAULT '[]';

CREATE TABLE filtered_entries (
  id          INTEGER PRIMARY KEY,
  feed_id     INTEGER NOT NULL REFERENCES feeds(id) ON DELETE CASCADE,
  dedupe_key  TEXT    NOT NULL,
  url         TEXT,
  title       TEXT    NOT NULL,
  filtered_at INTEGER NOT NULL,
  UNIQUE (feed_id, dedupe_key)
) STRICT;
CREATE INDEX filtered_entries_recent ON filtered_entries(filtered_at DESC, id DESC);
