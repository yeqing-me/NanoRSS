//! Schema migrations keyed by `PRAGMA user_version`.

use anyhow::Context;
use rusqlite::Connection;

/// Ordered migrations; index + 1 is the resulting `user_version`.
const MIGRATIONS: &[(&str, &str)] = &[
    ("0001_init", include_str!("../../migrations/0001_init.sql")),
    ("0002_body_hash", include_str!("../../migrations/0002_body_hash.sql")),
    ("0003_publish_feeds", include_str!("../../migrations/0003_publish_feeds.sql")),
    ("0004_feed_icons", include_str!("../../migrations/0004_feed_icons.sql")),
    ("0005_fulltext", include_str!("../../migrations/0005_fulltext.sql")),
    ("0006_user_agent", include_str!("../../migrations/0006_user_agent.sql")),
    ("0007_source_hash", include_str!("../../migrations/0007_source_hash.sql")),
    ("0008_unread_timeline", include_str!("../../migrations/0008_unread_timeline.sql")),
    ("0009_state_and_identity", include_str!("../../migrations/0009_state_and_identity.sql")),
    ("0010_nodeseek", include_str!("../../migrations/0010_nodeseek.sql")),
    ("0011_nodeseek_cursor", include_str!("../../migrations/0011_nodeseek_cursor.sql")),
    ("0012_keyword_filter", include_str!("../../migrations/0012_keyword_filter.sql")),
    ("0013_filtered_rule", include_str!("../../migrations/0013_filtered_rule.sql")),
];

pub fn latest_version() -> i64 {
    MIGRATIONS.len() as i64
}

/// What `PRAGMA user_version` says about a database, before anything is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchemaState {
    /// At this version (0: empty); the migrations after it are pending.
    Known(usize),
    /// Written by a newer binary.
    Newer(i64),
    /// Not a value any NanoRSS binary writes.
    Invalid(i64),
}

impl SchemaState {
    fn of(version: i64) -> Self {
        match usize::try_from(version) {
            Err(_) => Self::Invalid(version),
            Ok(v) if v > MIGRATIONS.len() => Self::Newer(version),
            Ok(v) => Self::Known(v),
        }
    }
}

pub fn run(conn: &mut Connection) -> anyhow::Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let latest = latest_version();
    let current = match SchemaState::of(version) {
        SchemaState::Known(v) => v,
        SchemaState::Newer(v) => anyhow::bail!(
            "database schema version {v} is newer than this binary supports ({latest}); refusing to start"
        ),
        SchemaState::Invalid(v) => anyhow::bail!("database schema version {v} is invalid; refusing to start"),
    };

    for (idx, (name, sql)) in MIGRATIONS.iter().enumerate().skip(current) {
        let version = idx as i64 + 1;
        let tx = conn.transaction()?;
        tx.execute_batch(sql).with_context(|| format!("migration {name} failed"))?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
        tracing::info!(migration = name, version, "applied migration");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_are_numbered_in_order() {
        for (idx, (name, sql)) in MIGRATIONS.iter().enumerate() {
            assert!(name.starts_with(&format!("{:04}_", idx + 1)), "{name} at position {}", idx + 1);
            assert!(!sql.trim().is_empty(), "{name} is empty");
        }
    }

    #[test]
    fn migrating_twice_is_a_no_op() {
        let mut conn = Connection::open_in_memory().unwrap();
        run(&mut conn).unwrap();
        run(&mut conn).unwrap();
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, latest_version());
    }

    /// A database written by the first release keeps every row when it is brought up to date, and the columns added
    /// since then read as their defaults.
    #[test]
    fn upgrading_a_v1_database_keeps_its_rows() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATIONS[0].1).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute_batch(
            "INSERT INTO settings (key, value) VALUES ('page_size', '20');
             INSERT INTO folders (id, name, position, created_at) VALUES (1, 'News', 0, 10);
             INSERT INTO feeds (id, kind, url, title, folder_id, next_fetch_at, created_at, updated_at)
               VALUES (1, 'feed', 'https://a.example/feed', 'A', 1, 100, 10, 10),
                      (2, 'feed', 'https://b.example/feed', 'B', NULL, 100, 10, 10);
             INSERT INTO entries (feed_id, dedupe_key, url, title, content_html, content_hash, first_seen_at, sort_at,
                                  read_at, starred_at)
               VALUES (1, 'id:1', 'https://a.example/1', 'One', '<p>one</p>', x'01', 20, 20, 30, NULL),
                      (1, 'id:2', NULL, 'Two', NULL, x'02', 21, 21, NULL, 40),
                      (2, 'id:3', NULL, 'Three', NULL, x'03', 22, 22, NULL, NULL);
             INSERT INTO entry_tombstones (feed_id, dedupe_key, deleted_at) VALUES (2, 'id:0', 5);
             INSERT INTO collections (id, slug, title, enabled, created_at, updated_at)
               VALUES (1, 'reads', 'Reads', 1, 10, 10);",
        )
        .unwrap();

        run(&mut conn).unwrap();

        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, latest_version());
        let count = |table: &str| -> i64 {
            conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
        };
        for (table, n) in
            [("settings", 1), ("folders", 1), ("feeds", 2), ("entries", 3), ("entry_tombstones", 1), ("collections", 1)]
        {
            assert_eq!(count(table), n, "{table}");
        }
        let entry: (String, Option<String>, Option<i64>, Option<String>, Option<i64>) = conn
            .query_row(
                "SELECT title, content_html, read_at, full_html, full_at FROM entries WHERE dedupe_key = 'id:1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(entry, ("One".into(), Some("<p>one</p>".into()), Some(30), None, None));
        let feed: (String, Option<i64>, Option<Vec<u8>>, i64, Option<String>) = conn
            .query_row("SELECT title, folder_id, body_hash, fulltext, user_agent FROM feeds WHERE id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap();
        assert_eq!(feed, ("A".into(), Some(1), None, 0, None));
        let publish_feeds: i64 =
            conn.query_row("SELECT publish_feeds FROM collections WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(publish_feeds, 1);
        // Every column and table added since the first release is there, with its default.
        let source_hash: Option<Vec<u8>> =
            conn.query_row("SELECT source_hash FROM entries WHERE dedupe_key = 'id:1'", [], |r| r.get(0)).unwrap();
        assert_eq!(source_hash, None);
        assert_eq!(count("feed_icons"), 0);
        let (rev, salt): (i64, Option<String>) = conn
            .query_row("SELECT config_rev, public_salt FROM feeds WHERE id = 2", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((rev, salt), (0, None));
        let fk: Vec<String> = conn
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(fk.is_empty(), "{fk:?}");
    }

    #[test]
    fn nodeseek_cursor_backfills_from_existing_entries_and_tombstones() {
        let mut conn = Connection::open_in_memory().unwrap();
        let upto = MIGRATIONS.iter().position(|(name, _)| *name == "0011_nodeseek_cursor").unwrap();
        for (name, sql) in &MIGRATIONS[..upto] {
            conn.execute_batch(sql).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        conn.pragma_update(None, "user_version", upto as i64).unwrap();
        conn.execute_batch(
            "INSERT INTO feeds (id, kind, url, title, next_fetch_at, created_at, updated_at, nodeseek_mode)
               VALUES (1, 'feed', 'https://www.nodeseek.com/?sortBy=postTime', 'NodeSeek', 100, 10, 10, 'web'),
                      (2, 'feed', 'https://a.example/feed', 'A', 100, 10, 10, NULL),
                      (3, 'feed', 'https://www.nodeseek.com/?sortBy=postTime&page=2', 'NodeSeek', 100, 10, 10, 'web');
             INSERT INTO entries (feed_id, dedupe_key, url, title, content_html, content_hash, first_seen_at, sort_at)
               VALUES (1, 'id:105', 'https://www.nodeseek.com/post-105-1', '105', NULL, x'01', 20, 20),
                      (1, 'id:101', 'https://www.nodeseek.com/post-101-1', '101', NULL, x'02', 21, 21),
                      (2, 'id:5', 'https://a.example/5', 'Five', NULL, x'03', 22, 22);
             INSERT INTO entry_tombstones (feed_id, dedupe_key, deleted_at) VALUES (3, 'id:88', 5);",
        )
        .unwrap();
        run(&mut conn).unwrap();
        let cursor = |id: i64| -> Option<i64> {
            conn.query_row("SELECT nodeseek_cursor FROM feeds WHERE id = ?1", [id], |r| r.get(0)).unwrap()
        };
        assert_eq!(cursor(1), Some(101));
        assert_eq!(cursor(2), None);
        assert_eq!(cursor(3), Some(88));
    }

    /// No binary writes a negative version: such a database is refused, not migrated from scratch over its rows.
    #[test]
    fn a_negative_schema_version_refuses_to_start() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", -1).unwrap();
        let err = run(&mut conn).unwrap_err().to_string();
        assert!(err.contains("invalid"), "{err}");
        let tables: i64 = conn.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0)).unwrap();
        assert_eq!(tables, 0);
        assert_eq!(SchemaState::of(i64::MIN), SchemaState::Invalid(i64::MIN));
        assert_eq!(SchemaState::of(0), SchemaState::Known(0));
        assert_eq!(SchemaState::of(latest_version() + 1), SchemaState::Newer(latest_version() + 1));
    }

    /// Two active data keys (possible before 0009) are reduced to the newest, and a second one cannot be added.
    #[test]
    fn only_one_data_key_can_be_active() {
        let mut conn = Connection::open_in_memory().unwrap();
        for (name, sql) in &MIGRATIONS[..7] {
            conn.execute_batch(sql).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        conn.pragma_update(None, "user_version", 7).unwrap();
        conn.execute_batch(
            "INSERT INTO keyring (id, wrapped_dek, nonce, active, created_at) VALUES
               (1, x'00', x'00', 1, 1), (2, x'00', x'00', 1, 2), (3, x'00', x'00', 0, 3);",
        )
        .unwrap();
        run(&mut conn).unwrap();
        let active: Vec<i64> = conn
            .prepare("SELECT id FROM keyring WHERE active = 1")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(active, [2]);
        let err = conn.execute("UPDATE keyring SET active = 1 WHERE id = 3", []);
        assert!(err.is_err(), "a second active key must be refused");
    }

    /// A database from a newer binary is never touched: downgrading must not run with a schema it does not know.
    #[test]
    fn a_newer_schema_refuses_to_start() {
        let mut conn = Connection::open_in_memory().unwrap();
        run(&mut conn).unwrap();
        conn.pragma_update(None, "user_version", latest_version() + 1).unwrap();
        let err = run(&mut conn).unwrap_err().to_string();
        assert!(err.contains("newer than this binary supports"), "{err}");
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, latest_version() + 1);
    }
}
