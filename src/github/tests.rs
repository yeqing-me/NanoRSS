use super::*;

fn name(owner: &str, repo: &str) -> Option<RepoName> {
    Some(RepoName { owner: owner.into(), name: repo.into() })
}

#[test]
fn parses_repository_references() {
    assert_eq!(parse_repo("octo/demo"), name("octo", "demo"));
    assert_eq!(parse_repo("  octo/demo.js "), name("octo", "demo.js"));
    assert_eq!(parse_repo("https://github.com/octo/demo"), name("octo", "demo"));
    assert_eq!(parse_repo("https://github.com/octo/demo.git"), name("octo", "demo"));
    assert_eq!(parse_repo("https://www.github.com/octo/demo/releases/tag/v1"), name("octo", "demo"));
    assert_eq!(parse_repo("github.com/octo/demo/"), name("octo", "demo"));
    assert_eq!(parse_repo("HTTPS://GitHub.com/Octo/Demo"), name("Octo", "Demo"));
    for bad in [
        "",
        "octo",
        "octo/demo/extra",
        "https://gitlab.com/octo/demo",
        "https://github.com.evil.test/octo/demo",
        "https://github.com/octo",
        "-octo/demo",
        "octo/..",
        "octo/de mo",
        "octo/demo?x=1",
        "ftp://github.com/octo/demo",
    ] {
        assert_eq!(parse_repo(bad), None, "{bad:?}");
    }
}

#[test]
fn branch_names() {
    for ok in ["main", "release/1.x", "feature_a-b", "v1.2"] {
        assert!(valid_branch(ok), "{ok}");
    }
    for bad in ["", "a..b", "../x", "a//b", "/a", "a/", ".hidden", "x.lock", "a b", "a?b", "a#b", "a%2f"] {
        assert!(!valid_branch(bad), "{bad}");
    }
}

#[test]
fn source_lists() {
    let s = |kind, branch: Option<&str>| SourceSpec { kind, branch: branch.map(Into::into) };
    assert!(check_sources(&[s(SourceKind::Releases, None), s(SourceKind::Commits, Some("dev"))]).is_ok());
    assert!(check_sources(&[]).is_err());
    assert!(check_sources(&[s(SourceKind::Releases, Some("main"))]).is_err());
    assert!(check_sources(&[s(SourceKind::Commits, Some("a..b"))]).is_err());
    assert!(check_sources(&[s(SourceKind::Tags, None), s(SourceKind::Tags, None)]).is_err());
}

#[test]
fn atom_urls() {
    let e = Endpoints::default();
    let url = |kind, branch| e.atom("octo", "demo", kind, branch).unwrap().to_string();
    assert_eq!(url(SourceKind::Releases, None), "https://github.com/octo/demo/releases.atom");
    assert_eq!(url(SourceKind::Tags, None), "https://github.com/octo/demo/tags.atom");
    assert_eq!(url(SourceKind::Commits, None), "https://github.com/octo/demo/commits.atom");
    assert_eq!(url(SourceKind::Commits, Some("release/1.x")), "https://github.com/octo/demo/commits/release/1.x.atom");
}

#[test]
fn canonical_keys() {
    let sha = "0123456789abcdef0123456789ABCDEF01234567";
    assert_eq!(
        canonical_key(&format!("https://github.com/octo/demo/commit/{sha}")),
        Some(format!("gh:commit:{}", sha.to_ascii_lowercase()))
    );
    assert_eq!(canonical_key("https://github.com/octo/demo/releases/tag/v1.0.0"), Some("gh:tag:v1.0.0".into()));
    assert_eq!(canonical_key("https://github.com/octo/demo/releases/tag/pkg%40v1"), Some("gh:tag:pkg@v1".into()));
    assert_eq!(canonical_key("https://github.com/octo/demo/releases/tag/a/b"), Some("gh:tag:a/b".into()));
    assert_eq!(canonical_key("https://github.com/octo/demo/commit/xyz"), None);
    assert_eq!(canonical_key("https://github.com/octo/demo/releases"), None);
    assert_eq!(canonical_key("not a url"), None);
}

#[test]
fn api_timestamps() {
    assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(parse_time("2024-02-29T12:34:56Z"), Some(1_709_210_096));
    assert_eq!(parse_time("2000-03-01T00:00:00Z"), Some(951_868_800));
    for bad in ["", "2024-02-29 12:34:56Z", "2024-13-01T00:00:00Z", "2024-02-29T12:34:56+01:00", "+024-02-29T12:34:56Z"]
    {
        assert_eq!(parse_time(bad), None, "{bad}");
    }
}

/// REST backfill and the Atom feed must agree on dedupe keys, or every
/// overlapping release would show up twice.
#[test]
fn backfill_and_atom_share_keys() {
    let atom = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <id>tag:github.com,2008:https://github.com/octo/demo/releases</id>
  <title>Release notes from demo</title>
  <updated>2026-11-01T00:00:00Z</updated>
  <entry>
    <id>tag:github.com,2008:Repository/42/v2.0.0</id>
    <updated>2026-11-01T00:00:00Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/octo/demo/releases/tag/v2.0.0"/>
    <title>v2.0.0</title>
    <content type="html">&lt;p&gt;Notes&lt;/p&gt;</content>
  </entry>
  <entry>
    <id>tag:github.com,2008:Grit::Commit/0123456789abcdef0123456789abcdef01234567</id>
    <updated>2026-11-01T00:00:00Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/octo/demo/commit/0123456789abcdef0123456789abcdef01234567"/>
    <title>Fix things</title>
  </entry>
</feed>"#;
    let mut parsed = feed::parse(atom.as_bytes(), &Url::parse("https://github.com/octo/demo/releases.atom").unwrap())
        .unwrap()
        .entries;
    canonicalize(&mut parsed);

    let release: ApiRelease = serde_json::from_value(serde_json::json!({
        "html_url": "https://github.com/octo/demo/releases/tag/v2.0.0",
        "tag_name": "v2.0.0",
        "name": "",
        "body": "Line one\r\n\r\nLine <two>",
        "draft": false,
        "published_at": "2026-11-01T00:00:00Z",
        "author": {"login": "octo"}
    }))
    .unwrap();
    let r = release_entry(release).unwrap();
    assert_eq!(r.dedupe_key, parsed[0].dedupe_key);
    assert_eq!(r.title, "v2.0.0");
    assert_eq!(r.content_html.as_deref(), Some("<p>Line one</p><p>Line &lt;two&gt;</p>"));
    assert_eq!(r.published_at, parse_time("2026-11-01T00:00:00Z"));

    let commit: ApiCommit = serde_json::from_value(serde_json::json!({
        "sha": "0123456789abcdef0123456789abcdef01234567",
        "html_url": "https://github.com/octo/demo/commit/0123456789abcdef0123456789abcdef01234567",
        "commit": {
            "message": "Fix things\n\nLonger explanation.",
            "author": {"name": "Octo Cat", "date": "2026-10-31T00:00:00Z"},
            "committer": {"name": "GitHub", "date": "2026-11-01T00:00:00Z"}
        },
        "author": null
    }))
    .unwrap();
    let c = commit_entry(commit).unwrap();
    assert_eq!(c.dedupe_key, parsed[1].dedupe_key);
    assert_eq!(c.title, "Fix things");
    assert_eq!(c.author.as_deref(), Some("Octo Cat"));
    assert_eq!(c.published_at, parse_time("2026-11-01T00:00:00Z"));
}

/// The REST backfill writes only into the feed it was started for. When that feed is replaced while the call is in
/// flight (deleted, and its id taken by a new feed), the history is dropped instead of landing in the new feed.
#[tokio::test]
async fn backfill_into_a_replaced_feed_is_dropped() {
    use crate::safehttp::{Options, Policy, SafeHttp};
    use crate::testutil::{http_server, path, resp};
    use std::sync::OnceLock;

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let swap_store: Arc<OnceLock<Store>> = Arc::default();
    let swap = swap_store.clone();
    let api_json = |body: String| {
        let rate = "X-RateLimit-Limit: 5000\r\nX-RateLimit-Remaining: 4990\r\nX-RateLimit-Reset: 2000000000\r\n\
                    Content-Type: application/json\r\n";
        resp("200 OK", rate, body.as_bytes())
    };
    let release = |repo: &str| {
        let at = crate::public::rfc3339(store::now() - 3600);
        format!(
            r#"[{{"html_url": "https://github.com/o/{repo}/releases/tag/v1", "tag_name": "v1", "name": "v1",
                 "body": "notes", "draft": false, "published_at": "{at}"}}]"#
        )
    };
    let (keep, swapped) = (release("keep"), release("swap"));
    let addr = http_server(move |head| {
        Some(match path(head) {
            "/user" => api_json(r#"{"login": "octocat"}"#.to_owned()),
            "/repos/o/keep/releases?per_page=30" => api_json(keep.clone()),
            "/repos/o/swap/releases?per_page=30" => {
                // While the call is in flight, feed 2 is deleted and a new feed takes its id.
                let c = swap.get().unwrap().connect().unwrap();
                c.execute_batch(
                    "DELETE FROM feeds WHERE id = 2;
                     INSERT INTO feeds (id, kind, url, title, next_fetch_at, created_at, updated_at)
                       VALUES (2, 'feed', 'https://other.example/rss', 'Other', 1, 99, 99);",
                )
                .unwrap();
                api_json(swapped.clone())
            }
            _ => resp("404 Not Found", "", b""),
        })
    })
    .await;
    swap_store.set(store.clone()).ok().unwrap();

    let policy = Policy { allow_ports: vec![addr.port()] };
    let opts = Options { timeout: std::time::Duration::from_secs(3), ..Default::default() };
    let http = SafeHttp::for_tests(policy, opts, &[("api.github.test", "127.0.0.1")]);
    let kek = crate::secret::Kek::from_bytes(&[7u8; 32]).unwrap();
    let keyring = store.write(move |tx| crate::secret::Keyring::init(tx, &kek, 1)).await.unwrap();
    let fetcher = Fetcher::new(store.clone(), Arc::new(http), Arc::new(keyring), 4, 2);
    let endpoints = Endpoints {
        api: format!("http://api.github.test:{}/", addr.port()).parse().unwrap(),
        web: format!("http://github.test:{}/", addr.port()).parse().unwrap(),
    };
    let gh = GitHub::new(store.clone(), fetcher, endpoints);
    gh.set_token(Zeroizing::new("ghp_test".into())).await.unwrap().unwrap();
    store
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO feeds (id, kind, url, title, next_fetch_at, created_at, updated_at) VALUES
                   (1, 'github', 'https://github.com/o/keep/releases.atom', 'keep', 1, 1, 1),
                   (2, 'github', 'https://github.com/o/swap/releases.atom', 'swap', 1, 1, 1);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let meta = |name: &str| RepoMeta {
        gh_id: None,
        owner: "o".into(),
        name: name.into(),
        default_branch: Some("main".into()),
        is_private: false,
    };
    let count = |feed: i64| {
        store.read(move |c| {
            Ok(c.query_row("SELECT COUNT(*) FROM entries WHERE feed_id = ?1", [feed], |r| r.get::<_, i64>(0))?)
        })
    };

    gh.backfill(1, &meta("keep"), SourceKind::Releases, None).await.unwrap();
    assert_eq!(count(1).await.unwrap(), 1, "an unchanged feed gets its history");

    gh.backfill(2, &meta("swap"), SourceKind::Releases, None).await.unwrap();
    assert_eq!(count(2).await.unwrap(), 0, "the feed now under id 2 got another feed's history");
    let url: String =
        store.read(|c| Ok(c.query_row("SELECT url FROM feeds WHERE id = 2", [], |r| r.get(0))?)).await.unwrap();
    assert_eq!(url, "https://other.example/rss");
}

#[test]
fn commits_without_a_commit_date_use_the_author_date() {
    let commit: ApiCommit = serde_json::from_value(serde_json::json!({
        "html_url": "https://github.com/octo/demo/commit/0123456789abcdef0123456789abcdef01234567",
        "commit": {
            "message": "Fix",
            "author": {"name": "Octo Cat", "date": "2026-10-31T00:00:00Z"},
            "committer": {"name": "GitHub"}
        },
        "author": null
    }))
    .unwrap();
    assert_eq!(commit_entry(commit).unwrap().published_at, parse_time("2026-10-31T00:00:00Z"));
}

#[test]
fn secondary_rate_limits_are_recognised() {
    let body = br#"{"message":"You have exceeded a secondary rate limit. Please wait a few minutes.","documentation_url":"x"}"#;
    assert!(secondary_limit(body));
    assert!(secondary_limit(br#"{"message":"API rate limit exceeded for user ID 1."}"#));
    assert!(!secondary_limit(br#"{"message":"Resource not accessible by integration"}"#));
    assert!(!secondary_limit(b"rate limit"));
}
