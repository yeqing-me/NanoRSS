//! Runtime settings (`settings` table, JSON values) with built-in defaults.

use rusqlite::Connection;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Settings {
    /// Polling interval when a feed has no override and no history (seconds).
    pub default_interval: i64,
    /// Proxy used by feeds with `proxy_mode = 'inherit'`; `None` = direct.
    pub default_proxy_id: Option<i64>,
    pub retain_read_days: i64,
    pub retain_unread_days: i64,
    pub tombstone_days: i64,
    /// Reader preferences (used by the SPA).
    pub keyboard_shortcuts: bool,
    pub mark_read_on_open: bool,
    pub page_size: i64,
    /// Fetch and store the site icon of each feed.
    pub fetch_favicons: bool,
    /// `User-Agent` of outbound requests; `None` = the built-in one. A feed may name its own.
    pub user_agent: Option<String>,
    /// Image hosts whose images send the page origin as Referer instead of none (`docs/design.md` §5.5).
    pub referrer_whitelist: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_interval: 3600,
            default_proxy_id: None,
            retain_read_days: 60,
            retain_unread_days: 180,
            tombstone_days: 400,
            keyboard_shortcuts: true,
            mark_read_on_open: true,
            page_size: 50,
            fetch_favicons: true,
            user_agent: None,
            referrer_whitelist: vec!["i.111666.best".to_owned()],
        }
    }
}

pub const INTERVAL_RANGE: (i64, i64) = (300, 86_400);
pub const RETAIN_RANGE: (i64, i64) = (1, 3650);
pub const TOMBSTONE_RANGE: (i64, i64) = (30, 3650);
pub const PAGE_SIZE_RANGE: (i64, i64) = (10, 100);

impl Settings {
    /// One query over the whole (small) table: it runs on every fetch. A missing or malformed value keeps the
    /// default instead of breaking fetching; numbers are clamped to their range.
    pub fn load(conn: &Connection) -> anyhow::Result<Self> {
        fn set_from<T: DeserializeOwned>(field: &mut T, raw: &str) {
            if let Ok(v) = serde_json::from_str(raw) {
                *field = v;
            }
        }
        let mut s = Self::default();
        let mut st = conn.prepare_cached("SELECT key, value FROM settings")?;
        let mut rows = st.query([])?;
        while let Some(row) = rows.next()? {
            let raw: String = row.get(1)?;
            match row.get_ref(0)?.as_str()? {
                "default_interval" => set_from(&mut s.default_interval, &raw),
                "default_proxy_id" => set_from(&mut s.default_proxy_id, &raw),
                "retain_read_days" => set_from(&mut s.retain_read_days, &raw),
                "retain_unread_days" => set_from(&mut s.retain_unread_days, &raw),
                "tombstone_days" => set_from(&mut s.tombstone_days, &raw),
                "keyboard_shortcuts" => set_from(&mut s.keyboard_shortcuts, &raw),
                "mark_read_on_open" => set_from(&mut s.mark_read_on_open, &raw),
                "page_size" => set_from(&mut s.page_size, &raw),
                "fetch_favicons" => set_from(&mut s.fetch_favicons, &raw),
                // Stored already checked; a value that no longer passes falls back to the built-in one.
                "user_agent" => {
                    s.user_agent = serde_json::from_str::<Option<String>>(&raw)
                        .ok()
                        .flatten()
                        .and_then(|ua| crate::safehttp::ua::clean(&ua).ok().flatten());
                }
                // Stored already checked; entries that no longer pass are dropped, malformed keeps the default.
                "referrer_whitelist" => {
                    if let Ok(list) = serde_json::from_str::<Vec<String>>(&raw) {
                        s.referrer_whitelist = crate::feed::referrer::load_list(&list);
                    }
                }
                _ => {}
            }
        }
        let clamp = |v: &mut i64, (lo, hi): (i64, i64)| *v = (*v).clamp(lo, hi);
        clamp(&mut s.default_interval, INTERVAL_RANGE);
        clamp(&mut s.retain_read_days, RETAIN_RANGE);
        clamp(&mut s.retain_unread_days, RETAIN_RANGE);
        clamp(&mut s.tombstone_days, TOMBSTONE_RANGE);
        clamp(&mut s.page_size, PAGE_SIZE_RANGE);
        Ok(s)
    }
}

/// A partial update; `default_proxy_id: Some(None)` switches to direct, `user_agent: Some(None)` back to the
/// built-in one (the API layer checks the value first).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    pub default_interval: Option<i64>,
    #[serde(default, deserialize_with = "crate::store::double_option")]
    pub default_proxy_id: Option<Option<i64>>,
    pub retain_read_days: Option<i64>,
    pub retain_unread_days: Option<i64>,
    pub tombstone_days: Option<i64>,
    pub keyboard_shortcuts: Option<bool>,
    pub mark_read_on_open: Option<bool>,
    pub page_size: Option<i64>,
    pub fetch_favicons: Option<bool>,
    #[serde(default, deserialize_with = "crate::store::double_option")]
    pub user_agent: Option<Option<String>>,
    pub referrer_whitelist: Option<Vec<String>>,
}

impl Patch {
    /// First out-of-range field, as `(field, (min, max))`.
    pub fn out_of_range(&self) -> Option<(&'static str, (i64, i64))> {
        let checks = [
            ("default_interval", self.default_interval, INTERVAL_RANGE),
            ("retain_read_days", self.retain_read_days, RETAIN_RANGE),
            ("retain_unread_days", self.retain_unread_days, RETAIN_RANGE),
            ("tombstone_days", self.tombstone_days, TOMBSTONE_RANGE),
            ("page_size", self.page_size, PAGE_SIZE_RANGE),
        ];
        checks
            .into_iter()
            .find_map(|(name, v, (lo, hi))| v.filter(|v| !(lo..=hi).contains(v)).map(|_| (name, (lo, hi))))
    }

    pub fn apply(&self, conn: &Connection) -> anyhow::Result<()> {
        macro_rules! put {
            ($($field:ident),*) => {$(
                if let Some(v) = &self.$field {
                    set(conn, stringify!($field), v)?;
                }
            )*};
        }
        put!(
            default_interval,
            default_proxy_id,
            retain_read_days,
            retain_unread_days,
            tombstone_days,
            keyboard_shortcuts,
            mark_read_on_open,
            page_size,
            fetch_favicons,
            user_agent,
            referrer_whitelist
        );
        Ok(())
    }
}

pub fn set<T: serde::Serialize>(conn: &Connection, key: &str, value: &T) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        (key, serde_json::to_string(value)?),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn patch_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let c = store.connect().unwrap();
        assert_eq!(Settings::load(&c).unwrap(), Settings::default());

        let p: Patch =
            serde_json::from_str(r#"{"page_size": 20, "default_proxy_id": 3, "mark_read_on_open": false}"#).unwrap();
        assert_eq!(p.out_of_range(), None);
        p.apply(&c).unwrap();
        let s = Settings::load(&c).unwrap();
        assert_eq!((s.page_size, s.default_proxy_id, s.mark_read_on_open), (20, Some(3), false));

        // `null` clears, absence keeps.
        let p: Patch = serde_json::from_str(r#"{"default_proxy_id": null}"#).unwrap();
        p.apply(&c).unwrap();
        assert_eq!(Settings::load(&c).unwrap().default_proxy_id, None);
        let p: Patch = serde_json::from_str(r#"{"page_size": 5}"#).unwrap();
        assert_eq!(p.out_of_range(), Some(("page_size", PAGE_SIZE_RANGE)));
        assert!(serde_json::from_str::<Patch>(r#"{"bogus": 1}"#).is_err());

        let p: Patch = serde_json::from_str(r#"{"user_agent": "Reader/1.0"}"#).unwrap();
        p.apply(&c).unwrap();
        assert_eq!(Settings::load(&c).unwrap().user_agent.as_deref(), Some("Reader/1.0"));
        // A row that could not be a header value is ignored, not sent.
        set(&c, "user_agent", &"a\r\nb").unwrap();
        assert_eq!(Settings::load(&c).unwrap().user_agent, None);
        let p: Patch = serde_json::from_str(r#"{"user_agent": null}"#).unwrap();
        p.apply(&c).unwrap();
        assert_eq!(Settings::load(&c).unwrap().user_agent, None);

        let p: Patch =
            serde_json::from_str(r#"{"referrer_whitelist": ["Img.Example.COM", "img.example.com"]}"#).unwrap();
        p.apply(&c).unwrap();
        assert_eq!(Settings::load(&c).unwrap().referrer_whitelist, vec!["img.example.com"]);
        set(&c, "referrer_whitelist", &["a.test", "bad host", "a.test"]).unwrap();
        assert_eq!(Settings::load(&c).unwrap().referrer_whitelist, vec!["a.test"]);
        set(&c, "referrer_whitelist", &"{").unwrap();
        assert_eq!(Settings::load(&c).unwrap().referrer_whitelist, vec!["i.111666.best"]);
        assert_eq!(Settings::default().referrer_whitelist, vec!["i.111666.best"]);
    }

    #[test]
    fn malformed_and_out_of_range_values_fall_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let c = store.connect().unwrap();
        let raw = |key: &str, value: &str| {
            c.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                (key, value),
            )
            .unwrap();
        };
        raw("page_size", "\"many\"");
        raw("default_interval", "5");
        raw("retain_read_days", "999999");
        raw("tombstone_days", "{");
        raw("keyboard_shortcuts", "false");
        raw("default_proxy_id", "7");
        raw("user_agent", "42");
        raw("referrer_whitelist", "\"not a list\"");
        raw("unrelated", "1");
        let s = Settings::load(&c).unwrap();
        let d = Settings::default();
        assert_eq!(s.page_size, d.page_size);
        assert_eq!(s.default_interval, INTERVAL_RANGE.0);
        assert_eq!(s.retain_read_days, RETAIN_RANGE.1);
        assert_eq!(s.tombstone_days, d.tombstone_days);
        assert!(!s.keyboard_shortcuts);
        assert_eq!(s.default_proxy_id, Some(7));
        assert_eq!(s.user_agent, None);
        assert_eq!(s.referrer_whitelist, vec!["i.111666.best"]);
        raw("default_proxy_id", "null");
        assert_eq!(Settings::load(&c).unwrap().default_proxy_id, None);
    }
}
