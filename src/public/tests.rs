use super::*;
use crate::store::collections::Settings;
use proptest::prelude::*;

fn collection(show: ShowContent, hide_source_urls: bool) -> Collection {
    Collection {
        id: 7,
        slug: "my-reads".into(),
        settings: Settings {
            title: "Reads <&>".into(),
            description: Some("Things \"worth\" reading".into()),
            enabled: true,
            show_content: show,
            hide_source_urls,
            noindex: true,
            publish_opml: true,
            publish_feeds: true,
            max_items: 50,
        },
        feed_ids: vec![1],
        folder_ids: vec![],
        created_at: 1_700_000_000,
        updated_at: 1_700_000_000,
    }
}

fn entries() -> Vec<PublicEntry> {
    let source = PublicFeed {
        title: "Example & Co".into(),
        url: "https://example.com/feed.xml?token=secret".into(),
        site_url: Some("https://example.com/".into()),
    };
    vec![
        PublicEntry {
            identity: "00112233445566778899aabbccddeeff".into(),
            url: Some("https://example.com/a?x=1&y=2".into()),
            title: "First <script>alert(1)</script>".into(),
            author: Some("Ann".into()),
            summary_text: Some("Plain summary <b>not bold</b>".into()),
            content_html: Some("<p>Full <em>content</em></p>".into()),
            published_at: Some(1_700_000_100),
            updated_at: Some(1_700_000_200),
            sort_at: 1_700_000_100,
            source: source.clone(),
        },
        PublicEntry {
            identity: "ffeeddccbbaa99887766554433221100".into(),
            url: Some("javascript:alert(1)".into()),
            title: "Second".into(),
            author: None,
            summary_text: None,
            content_html: None,
            published_at: None,
            updated_at: None,
            sort_at: 1_699_999_000,
            source,
        },
    ]
}

fn view<'a>(c: &'a Collection, e: &'a [PublicEntry]) -> View<'a> {
    View {
        collection: c,
        base: "https://rss.example.org",
        entries: e,
        next: None,
        lang: Lang::ZhCn,
        referrer_whitelist: &[],
    }
}

#[test]
fn time_formats() {
    assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
    assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(rfc3339(1_700_000_000), "2023-11-14T22:13:20Z");
    // Clamped to what the format can say: four-digit years from 1970.
    assert_eq!(rfc3339(-1), "1970-01-01T00:00:00Z");
    assert_eq!(rfc3339(i64::MIN), "1970-01-01T00:00:00Z");
    assert_eq!(rfc3339(253_402_300_799), "9999-12-31T23:59:59Z");
    assert_eq!(rfc3339(i64::MAX), "9999-12-31T23:59:59Z");
    assert_eq!(rfc822(1_700_000_000), "Tue, 14 Nov 2023 22:13:20 GMT");
}

#[test]
fn cursors_roundtrip() {
    let e = entries();
    let c = cursor(&e[0]);
    assert_eq!(parse_cursor(&c), Some((1_700_000_100, "00112233445566778899aabbccddeeff")));
    for bad in ["", "1", "x.00112233445566778899aabbccddeeff", "1.0011", "1.00112233445566778899AABBCCDDEEFF"] {
        assert_eq!(parse_cursor(bad), None, "{bad}");
    }
}

#[test]
fn slugs() {
    for _ in 0..50 {
        let s = random_slug();
        assert_eq!(s.len(), 26);
        assert!(s.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7')), "{s}");
        assert_eq!(slug_problem(&s), None);
    }
    assert_ne!(random_slug(), random_slug());
    for ok in ["abc", "my-reads", "2026"] {
        assert_eq!(slug_problem(ok), None, "{ok}");
    }
    for bad in ["ab", "-abc", "abc-", "ABC", "a.b", "a/b", "style", "api", &"a".repeat(65)] {
        assert!(slug_problem(bad).is_some(), "{bad}");
    }
}

#[test]
fn html_escapes_and_hides() {
    let (c, e) = (collection(ShowContent::Full, true), entries());
    let html = html(&View { next: Some(cursor(&e[1])), ..view(&c, &e) });
    assert!(html.contains("<title>Reads &lt;&amp;&gt;</title>"));
    assert!(html.contains("First &lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!html.contains("<script"), "no scripts at all");
    assert!(
        html.contains("<a href=\"https://rss.example.org/p/my-reads/1700000100-00112233445566778899aabbccddeeff\">")
    );
    assert!(!html.contains("javascript:"), "only web links");
    assert!(html.contains("<div class=\"row__content\" dir=\"auto\"><p>Full <em>content</em></p></div>"));
    assert!(html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));
    assert!(html.contains("?before=1699999000.ffeeddccbbaa99887766554433221100"));
    assert!(html.contains("subscriptions.opml"));
    assert!(!html.contains("example.com/feed.xml") && !html.contains("href=\"https://example.com/\""));
}

#[test]
fn referrer_whitelist_rewrites_only_listed_image_hosts() {
    let (c, mut e) = (collection(ShowContent::Full, true), entries());
    let html_body = r#"<p><img src="https://img.example.com/a.png" alt="a" loading="lazy" referrerpolicy="no-referrer"> <img src="https://other.test/b.png" alt="b" loading="lazy" referrerpolicy="no-referrer"></p>"#;
    e[0].content_html = Some(html_body.into());
    let whitelist = vec!["example.com".to_string()];
    let v = View { referrer_whitelist: &whitelist, ..view(&c, &e) };
    let rewritten = r#"<img src="https://img.example.com/a.png" alt="a" loading="lazy" referrerpolicy="origin">"#;
    let untouched = r#"<img src="https://other.test/b.png" alt="b" loading="lazy" referrerpolicy="no-referrer">"#;
    let page = html(&v);
    assert!(page.contains(rewritten) && page.contains(untouched), "{page}");
    let entry = entry_html(&v, &e[0], None, None);
    assert!(entry.contains(rewritten) && entry.contains(untouched), "{entry}");
    let json_text = json(&v);
    let parsed: serde_json::Value = serde_json::from_str(&json_text).unwrap();
    let content = parsed["items"][0]["content_html"].as_str().unwrap();
    assert!(content.contains(rewritten) && content.contains(untouched), "{content}");
    let rss_xml = rss(&v);
    let feed = feed_rs::parser::parse(rss_xml.as_bytes()).unwrap();
    let summary = feed.entries[0].summary.as_ref().unwrap().content.as_str();
    assert!(summary.contains(rewritten) && summary.contains(untouched), "{summary}");
}

#[test]
fn html_show_modes() {
    let e = entries();
    let c = collection(ShowContent::Title, false);
    let html_title = html(&view(&c, &e));
    assert!(!html_title.contains("Plain summary") && !html_title.contains("Full <em>"));
    assert!(html_title.contains("href=\"https://example.com/\""), "site link when not hidden");
    let c = collection(ShowContent::Summary, false);
    let html_summary = html(&view(&c, &e));
    assert!(html_summary.contains("Plain summary &lt;b&gt;not bold&lt;/b&gt;"));
    assert!(!html_summary.contains("Full <em>"));
}

#[test]
fn rss_parses_back() {
    let (c, e) = (collection(ShowContent::Full, true), entries());
    let xml = rss(&view(&c, &e));
    assert!(!xml.contains("secret") && !xml.contains("<source"));
    let feed = feed_rs::parser::parse(xml.as_bytes()).unwrap();
    assert_eq!(feed.title.unwrap().content, "Reads <&>");
    assert_eq!(feed.entries.len(), 2);
    let first = &feed.entries[0];
    assert_eq!(first.id, "tag:nanorss,2026:00112233445566778899aabbccddeeff");
    assert_eq!(first.title.as_ref().unwrap().content, "First <script>alert(1)</script>");
    assert_eq!(first.links[0].href, "https://example.com/a?x=1&y=2");
    assert_eq!(first.summary.as_ref().unwrap().content, "<p>Full <em>content</em></p>");
    assert_eq!(first.published.as_ref().unwrap().timestamp().as_second(), 1_700_000_100);
    assert!(feed.entries[1].links.is_empty());

    let c = collection(ShowContent::Summary, false);
    let xml = rss(&view(&c, &e));
    assert!(xml.contains("<source url=\"https://example.com/\">Example &amp; Co</source>"));
}

#[test]
fn atom_parses_back() {
    let (c, e) = (collection(ShowContent::Full, true), entries());
    let xml = atom(&view(&c, &e));
    assert!(!xml.contains("secret"));
    let feed = feed_rs::parser::parse(xml.as_bytes()).unwrap();
    assert_eq!(feed.id, "https://rss.example.org/p/my-reads");
    assert_eq!(feed.updated.unwrap().timestamp().as_second(), 1_700_000_200);
    let first = &feed.entries[0];
    assert_eq!(first.content.as_ref().unwrap().body.as_deref(), Some("<p>Full <em>content</em></p>"));
    assert_eq!(first.authors[0].name.as_deref(), Some("Ann"));
    assert_eq!(first.updated.as_ref().unwrap().timestamp().as_second(), 1_700_000_200);
    let second = &feed.entries[1];
    assert_eq!(second.updated.as_ref().unwrap().timestamp().as_second(), 1_699_999_000);
}

#[test]
fn json_feed_parses_back() {
    let (c, e) = (collection(ShowContent::Summary, true), entries());
    let text = json(&view(&c, &e));
    assert!(!text.contains("secret") && !text.contains("example.com/\""));
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["version"], "https://jsonfeed.org/version/1.1");
    assert_eq!(v["feed_url"], "https://rss.example.org/p/my-reads/feed.json");
    assert_eq!(v["items"][0]["content_text"], "Plain summary <b>not bold</b>");
    assert_eq!(v["items"][0]["date_published"], "2023-11-14T22:15:00Z");
    assert_eq!(v["items"][1]["content_text"], "Second", "one content field is required");
    assert!(v["items"][1].get("url").is_none());
    assert_eq!(v["items"][0]["_nanorss"]["source"]["title"], "Example & Co");
    let feed = feed_rs::parser::parse(text.as_bytes()).unwrap();
    assert_eq!(feed.entries.len(), 2);
}

#[test]
fn opml_lists_feed_urls() {
    let (c, e) = (collection(ShowContent::Summary, true), entries());
    let feeds = vec![e[0].source.clone()];
    let xml = opml(&view(&c, &e), &feeds);
    assert!(xml.contains("xmlUrl=\"https://example.com/feed.xml?token=secret\""));
    let parsed = crate::opml::parse(xml.as_bytes()).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].title.as_deref(), Some("Example & Co"));
}

#[test]
fn chrome_language_negotiation() {
    for (header, want) in [
        (None, Lang::En),
        (Some(""), Lang::En),
        (Some("zh"), Lang::ZhCn),
        (Some("zh-CN,zh;q=0.9,en;q=0.8"), Lang::ZhCn),
        (Some("zh-CN;q=0.9,en;q=0.8"), Lang::ZhCn),
        (Some("zh-TW"), Lang::ZhCn),
        (Some("en-US,en;q=0.9,zh-CN;q=0.8"), Lang::En),
        (Some("en;q=0.5, ZH-cn;q=0.7"), Lang::ZhCn),
        (Some("fr"), Lang::En),
        (Some("fr-FR,fr;q=0.9,zh;q=0.5"), Lang::ZhCn),
        (Some("zh;q=0, en;q=0.1"), Lang::En),
        (Some("*"), Lang::En),
        // An invalid weight makes its tag invalid, not preferred.
        (Some("de, zh;q=garbage"), Lang::En),
        (Some("zh;q=NaN, en;q=0.1"), Lang::En),
        (Some("zh;q=inf, en;q=0.1"), Lang::En),
        (Some("zh;q=2, en;q=0.1"), Lang::En),
        (Some("zh;q=-1, en;q=0.1"), Lang::En),
        // `q` is case-insensitive and may have whitespace around `=`.
        (Some("en;q=0.2, zh;Q=0.9"), Lang::ZhCn),
        (Some("en;q=0.2, zh; q = 0.9"), Lang::ZhCn),
    ] {
        assert_eq!(Lang::negotiate(header), want, "{header:?}");
    }
}

#[test]
fn html_chrome_follows_language_content_does_not() {
    let (c, e) = (collection(ShowContent::Summary, true), entries());
    let next = Some(cursor(&e[1]));
    let zh = html(&View { next: next.clone(), ..view(&c, &e) });
    assert!(zh.contains("<html lang=\"zh-CN\">"));
    // 2023-11-14 22:15 UTC was a Tuesday; 1_699_999_000 is the same day.
    assert!(zh.contains(">2023年11月14日<span>星期二 · UTC</span></h2>"), "{zh}");
    assert_eq!(zh.matches("class=\"day\"").count(), 1, "one day, one group");
    assert!(zh.contains(">22:15</time>") && zh.contains(">21:56</time>"));
    assert!(zh.contains("aria-label=\"订阅这个页面\"") && zh.contains("更早的文章</a>"));
    let en = html(&View { next, lang: Lang::En, ..view(&c, &e) });
    assert!(en.contains("<html lang=\"en\">"));
    assert!(en.contains(">November 14, 2023<span>Tuesday · UTC</span></h2>"), "{en}");
    assert!(en.contains("aria-label=\"Subscribe to this page\"") && en.contains("Older articles</a>"));
    // The owner's and feeds' own text is never translated.
    for page in [&zh, &en] {
        assert!(page.contains("<title>Reads &lt;&amp;&gt;</title>"));
        assert!(page.contains("Plain summary &lt;b&gt;not bold&lt;/b&gt;"));
        assert!(page.contains("<span class=\"mark\" aria-hidden=\"true\">E</span>"));
        assert!(page.contains("<span class=\"row__by\" dir=\"auto\">Ann</span>"));
    }
}

#[test]
fn html_empty_and_untitled() {
    let c = collection(ShowContent::Title, true);
    assert!(html(&view(&c, &[])).contains("<p class=\"pub__empty\">还没有文章。新文章抓取后会出现在这里。</p>"));
    let en = html(&View { lang: Lang::En, ..view(&c, &[]) });
    assert!(en.contains("<p class=\"pub__empty\">No articles yet."));
    assert!(!en.contains("class=\"day\""), "no empty groups");
    let mut e = entries();
    e[0].title = "  ".into();
    let page = html(&view(&c, &e));
    assert!(page.contains("<h3 class=\"row__title row__title--none\"><a href=\"https://example.com/a?x=1&amp;y=2\" target=\"_blank\" rel=\"noopener noreferrer nofollow\">（无标题）</a></h3>"));
}

#[test]
fn days_group_entries() {
    let c = collection(ShowContent::Title, true);
    let mut e = entries();
    e[1].sort_at = 1_700_000_100 - 2 * 86_400;
    let page = html(&View { lang: Lang::En, ..view(&c, &e) });
    assert_eq!(page.matches("<section class=\"day\"").count(), 2);
    assert!(page.contains(">November 12, 2023<span>Sunday · UTC</span></h2>"));
    assert_eq!(page.matches("</section>").count(), 2, "every group is closed");
}

#[test]
fn entry_keys_roundtrip() {
    let e = entries();
    assert_eq!(entry_key(&e[0]), "1700000100-00112233445566778899aabbccddeeff");
    assert_eq!(parse_entry_key(&entry_key(&e[0])), Some((1_700_000_100, "00112233445566778899aabbccddeeff")));
    assert_eq!(parse_entry_key("-5-00112233445566778899aabbccddeeff"), Some((-5, "00112233445566778899aabbccddeeff")));
    for bad in ["", "feed.xml", "1-0011", "x-00112233445566778899aabbccddeeff", "1.00112233445566778899aabbccddeeff"] {
        assert_eq!(parse_entry_key(bad), None, "{bad}");
    }
}

#[test]
fn list_links_leave_in_new_tabs() {
    let e = entries();
    // Titles only: the title is the way to the original.
    let c = collection(ShowContent::Title, false);
    let page = html(&view(&c, &e));
    assert!(page.contains(
        "<a href=\"https://example.com/a?x=1&amp;y=2\" target=\"_blank\" rel=\"noopener noreferrer nofollow\">"
    ));
    assert!(!page.contains("/p/my-reads/1700000100-"), "no entry pages");
    assert!(page.contains("href=\"https://example.com/\" target=\"_blank\""), "source site");
    // Every page closes with the credit.
    assert!(page.contains("<footer class=\"pub__foot\"><p class=\"credit\">Powered by<a class=\"credit__brand\""));
    assert!(page.trim_end().ends_with("</html>"));
}

#[test]
fn entry_page() {
    let (c, e) = (collection(ShowContent::Full, false), entries());
    let v = view(&c, &[]);
    let page = entry_html(&v, &e[0], None, Some(&e[1]));
    assert!(page.contains("<title>First &lt;script&gt;alert(1)&lt;/script&gt; · Reads &lt;&amp;&gt;</title>"));
    assert!(!page.contains("<script"), "no scripts at all");
    assert!(page.contains("<a class=\"pub__back\" href=\"https://rss.example.org/p/my-reads\">"));
    assert!(page.contains(
        "<h1 class=\"entry__title\" dir=\"auto\"><a href=\"https://example.com/a?x=1&amp;y=2\" target=\"_blank\""
    ));
    assert!(page.contains("<time datetime=\"2023-11-14T22:15:00Z\">2023年11月14日 22:15 UTC</time>"));
    assert!(page.contains(">example.com<svg"), "host of the original");
    assert!(page.contains("<div class=\"prose\" dir=\"auto\"><p>Full <em>content</em></p></div>"));
    // Newest entry: nothing before it, the older one after it.
    assert!(page.contains("aria-disabled=\"true\"><span class=\"pager__label\"><svg"));
    assert!(page.contains("上一篇</span><span class=\"pager__title\">没有了</span>"));
    assert!(page.contains("href=\"https://rss.example.org/p/my-reads/1699999000-ffeeddccbbaa99887766554433221100\""));
    assert!(page.contains("<footer class=\"pub__foot\">"));

    // The older entry: untitled neighbour text, a bad link stays plain, summary fallback.
    let en = View { lang: Lang::En, ..view(&c, &[]) };
    let page = entry_html(&en, &e[1], Some(&e[0]), None);
    assert!(!page.contains("javascript:"));
    assert!(page.contains("<h1 class=\"entry__title\" dir=\"auto\">Second</h1>"));
    assert!(!page.contains("class=\"prose\""), "nothing to show");
    assert!(page.contains("Next<svg") && page.contains(">No more</span>"));
    assert!(page.contains(">November 14, 2023, 21:56 UTC</time>"));

    let c = collection(ShowContent::Summary, true);
    let page = entry_html(&view(&c, &[]), &e[0], None, None);
    assert!(page.contains("<div class=\"prose\" dir=\"auto\"><p>Plain summary &lt;b&gt;not bold&lt;/b&gt;</p></div>"));
    assert!(!page.contains("href=\"https://example.com/\""), "source site hidden");
}

// UI audit 2026-12, A4: the page's times are UTC and said nothing about it. For any two entries, they share
// a day group exactly when they fall on the same UTC day, every heading says UTC, and each row's time is the
// UTC time of its entry.
proptest! {
    #[test]
    fn days_are_utc_days_and_say_so(a in 0i64..4_102_444_800, gap in 0i64..3 * 86_400) {
        let c = collection(ShowContent::Title, true);
        let mut e = entries();
        e[0].sort_at = a;
        e[1].sort_at = a - gap;
        let page = html(&view(&c, &e));
        let same_day = a.div_euclid(86_400) == (a - gap).div_euclid(86_400);
        let groups = page.matches("<section class=\"day\"").count();
        prop_assert_eq!(groups, if same_day { 1 } else { 2 });
        prop_assert_eq!(page.matches(" · UTC</span></h2>").count(), groups);
        for at in [a, a - gap] {
            let time = format!(">{}</time>", &rfc3339(at)[11..16]);
            prop_assert!(page.contains(&time), "{}", time);
        }
    }
}

#[test]
fn entry_time_says_utc() {
    let c = collection(ShowContent::Full, false);
    let mut e = entries();
    // 23:59 UTC on 2023-11-14 is a different date in most of Asia: the page must say which clock it reads.
    e[0].published_at = Some(1_700_006_340);
    let page = entry_html(&view(&c, &[]), &e[0], None, None);
    assert!(page.contains("<time datetime=\"2023-11-14T23:59:00Z\">2023年11月14日 23:59 UTC</time>"), "{page}");
}

// UI audit 2026-12, R11: a monogram of 「一」 looked like a minus or a collapse button. For any title, the
// monogram is never a symbol-like character, and it is the first letter or digit of the title that is not one.
proptest! {
    #[test]
    fn monogram_skips_symbol_like_characters(
        title in prop::collection::vec(
            prop_oneof![
                prop::sample::select(SYMBOL_LIKE.to_vec()),
                prop::sample::select(vec!['日', '报', 'a', 'Z', '7', ' ', '-', '·', '#']),
                any::<char>(),
            ],
            0..12,
        )
    ) {
        let title: String = title.into_iter().collect();
        let m = monogram(&title);
        prop_assert!(!m.is_empty());
        prop_assert!(!m.chars().any(|c| SYMBOL_LIKE.contains(&c)), "{:?} -> {:?}", title, m);
        let want = title
            .chars()
            .find(|c| c.is_alphanumeric() && !SYMBOL_LIKE.contains(c))
            .map_or_else(|| "#".to_owned(), |c| c.to_uppercase().collect());
        prop_assert_eq!(m, want);
    }
}

#[test]
fn monogram_examples() {
    assert_eq!(monogram("一天一个设计"), "天");
    assert_eq!(monogram("三十而立"), "而");
    assert_eq!(monogram("一二三"), "#");
    assert_eq!(monogram("  example"), "E");
    assert_eq!(monogram("少数派"), "少");
}

// UI audit 2026-12, A9: a long article title took seven lines at 30px. A long title gets the smaller size;
// a short one, Latin or CJK, does not.
#[test]
fn long_entry_titles_step_down() {
    let c = collection(ShowContent::Full, false);
    let mut e = entries();
    let title = |e: &PublicEntry| entry_html(&view(&c, &[]), e, None, None);
    e[0].title = "短标题".into();
    assert!(title(&e[0]).contains("<h1 class=\"entry__title\" dir=\"auto\">"));
    e[0].title = "很".repeat(59);
    assert!(title(&e[0]).contains("<h1 class=\"entry__title\" dir=\"auto\">"), "118 wide is not long");
    e[0].title = "很".repeat(60);
    assert!(title(&e[0]).contains("<h1 class=\"entry__title entry__title--long\" dir=\"auto\">"));
    e[0].title = "word ".repeat(24);
    assert!(title(&e[0]).contains("entry__title--long"), "120 Latin letters are long");
}

// UI audit 2026-12, A8: the feed icon stood in front of the first format only. The group has one label, and
// the formats are set apart by dots.
#[test]
fn feed_formats_have_one_label() {
    let (c, e) = (collection(ShowContent::Summary, true), entries());
    let zh = html(&view(&c, &e));
    assert!(zh.contains("<span class=\"pub__formats-label\"><svg class=\"icon\""));
    assert!(zh.contains("</svg>订阅</span><a href=\"https://rss.example.org/p/my-reads/feed.xml\">RSS</a>"));
    assert_eq!(zh.matches("class=\"pub__sep\"").count(), 3, "four formats, three dots");
    let en = html(&View { lang: Lang::En, ..view(&c, &e) });
    assert!(en.contains("</svg>Subscribe</span>"));
}

/// The declarations of the stylesheet rule whose selector starts a line, e.g. `.pub__back`.
fn style_rule(selector: &str) -> &'static str {
    let start = STYLE.find(&format!("\n{selector} {{")).unwrap_or_else(|| panic!("no rule for {selector}"));
    let body = &STYLE[start + selector.len() + 3..];
    &body[..body.find('}').expect("rule closes")]
}

// The label in front of the formats is an inline flex box whose first item is the feed icon. A flex box with no
// baseline-aligned item takes its baseline from its first item, and an svg has none: its bottom edge stood in and
// lifted 「订阅」 about 3px above RSS / Atom / JSON Feed. The text must give the baseline, the icon only centre.
#[test]
fn feed_formats_label_sits_on_the_links_baseline() {
    assert!(style_rule(".pub__formats").contains("align-items: baseline"), "the formats share one baseline");
    assert!(style_rule(".pub__formats-label").contains("align-items: baseline"), "the label's text gives its baseline");
    assert!(style_rule(".pub__formats .icon").contains("align-self: center"), "the icon centres on the text");
}

// The page grid's implicit auto column grew to the min-content width of the entry page's back link (one nowrap
// line), so a long collection name widened the page past the screen instead of taking its ellipsis.
#[test]
fn back_link_never_widens_the_page() {
    assert!(style_rule(".pub").contains("grid-template-columns: minmax(0, 1fr)"), "the column stays the page's width");
    let back = style_rule(".pub__back");
    assert!(back.contains("max-width:") && back.contains("min-width: 0"), "capped in the phone column too");
    let name = style_rule(".pub__back span");
    assert!(name.contains("text-overflow: ellipsis") && name.contains("white-space: nowrap"));
}

/// JSON Feed as it was built before it was serialised from borrowed structs: a `serde_json::Value` tree.
fn json_as_value_tree(v: &View<'_>) -> String {
    let c = &v.collection.settings;
    let home = v.home();
    let items: Vec<serde_json::Value> = v
        .entries
        .iter()
        .map(|e| {
            let mut item = serde_json::json!({ "id": item_id(e), "title": e.title });
            let obj = item.as_object_mut().unwrap();
            if let Some(u) = link(e) {
                obj.insert("url".into(), u.into());
            }
            match (v.show(), &e.content_html, &e.summary_text) {
                (ShowContent::Full, Some(h), _) => obj.insert("content_html".into(), h.as_str().into()),
                (ShowContent::Summary | ShowContent::Full, _, Some(s)) => {
                    obj.insert("content_text".into(), s.as_str().into())
                }
                _ => obj.insert("content_text".into(), e.title.as_str().into()),
            };
            if let Some(at) = e.published_at {
                obj.insert("date_published".into(), rfc3339(at).into());
            }
            if let Some(at) = e.updated_at {
                obj.insert("date_modified".into(), rfc3339(at).into());
            }
            if let Some(a) = &e.author {
                obj.insert("authors".into(), serde_json::json!([{ "name": a }]));
            }
            let mut source = serde_json::json!({ "title": e.source.title });
            if let Some(site) = v.site_url(&e.source) {
                source["home_page_url"] = site.into();
            }
            obj.insert("_nanorss".into(), serde_json::json!({ "source": source }));
            item
        })
        .collect();
    let mut feed = serde_json::json!({
        "version": "https://jsonfeed.org/version/1.1",
        "title": c.title,
        "home_page_url": home,
        "feed_url": format!("{home}/feed.json"),
        "items": items,
    });
    if let Some(d) = &c.description {
        feed["description"] = d.as_str().into();
    }
    feed.to_string()
}

const SHOWS: [ShowContent; 3] = [ShowContent::Title, ShowContent::Summary, ShowContent::Full];

#[test]
fn json_feed_bytes_are_unchanged() {
    for show in SHOWS {
        for hide in [false, true] {
            let mut c = collection(show, hide);
            let e = entries();
            assert_eq!(json(&view(&c, &e)), json_as_value_tree(&view(&c, &e)), "{show:?} {hide}");
            c.settings.description = None;
            assert_eq!(json(&view(&c, &[])), json_as_value_tree(&view(&c, &[])), "{show:?} {hide}");
        }
    }
}

/// Only `full` collections load `content_html` (`collections::select`); every other mode must not need it.
#[test]
fn only_full_pages_read_the_content() {
    for show in [ShowContent::Title, ShowContent::Summary] {
        let c = collection(show, false);
        let with = entries();
        let without: Vec<PublicEntry> =
            entries().into_iter().map(|e| PublicEntry { content_html: None, ..e }).collect();
        let (a, b) = (view(&c, &with), view(&c, &without));
        assert_eq!(html(&a), html(&b), "{show:?}");
        assert_eq!(rss(&a), rss(&b), "{show:?}");
        assert_eq!(atom(&a), atom(&b), "{show:?}");
        assert_eq!(json(&a), json(&b), "{show:?}");
        assert_eq!(
            entry_html(&a, &with[0], None, Some(&with[1])),
            entry_html(&b, &without[0], None, Some(&without[1]))
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Whatever the entries hold (quotes, control characters, any Unicode), the JSON Feed is byte for byte what the
    /// value tree gave.
    #[test]
    fn json_feed_matches_the_value_tree(
        show in prop::sample::select(SHOWS.to_vec()),
        hide in any::<bool>(),
        title in any::<String>(),
        author in proptest::option::of(any::<String>()),
        summary in proptest::option::of(any::<String>()),
        content in proptest::option::of(any::<String>()),
        url in proptest::option::of(prop::sample::select(vec!["https://e.example/a", "ftp://x", "http://h/\"q\""])),
        published in proptest::option::of(0i64..4_000_000_000),
        updated in proptest::option::of(0i64..4_000_000_000),
    ) {
        let c = collection(show, hide);
        let mut e = entries();
        e[1] = PublicEntry {
            title,
            author,
            summary_text: summary,
            content_html: content,
            url: url.map(String::from),
            published_at: published,
            updated_at: updated,
            ..e[1].clone()
        };
        prop_assert_eq!(json(&view(&c, &e)), json_as_value_tree(&view(&c, &e)));
    }
}

#[test]
fn xml_formats_drop_characters_xml_cannot_carry() {
    let c = collection(ShowContent::Full, false);
    let mut e = entries();
    e[0].title = "Bell\u{7}ed \u{FFFF}title\ttab".into();
    e[0].content_html = Some("<p>nul\0 here</p>".into());
    e[0].author = Some("A\u{1B}nn".into());
    let mut feeds = vec![e[0].source.clone()];
    feeds[0].title = "Feed\u{8}".into();
    for doc in [rss(&view(&c, &e)), atom(&view(&c, &e)), opml(&view(&c, &e), &feeds)] {
        assert!(!doc.chars().any(xml_illegal), "{doc}");
        assert!(quick_xml::Reader::from_str(&doc).read_event().is_ok());
    }
    let feed = feed_rs::parser::parse(rss(&view(&c, &e)).as_bytes()).unwrap();
    assert_eq!(feed.entries[0].title.as_ref().unwrap().content, "Belled title\ttab");
    let feed = feed_rs::parser::parse(atom(&view(&c, &e)).as_bytes()).unwrap();
    assert_eq!(feed.entries[0].authors[0].name.as_deref(), Some("Ann"));
    assert_eq!(crate::opml::parse(opml(&view(&c, &e), &feeds).as_bytes()).unwrap()[0].title.as_deref(), Some("Feed"));
}

#[test]
fn future_dates_do_not_date_the_collection() {
    let c = collection(ShowContent::Summary, true);
    let mut e = entries();
    e[0].updated_at = Some(i64::MAX / 2);
    let before = crate::store::now();
    let feed = feed_rs::parser::parse(atom(&view(&c, &e)).as_bytes()).unwrap();
    let updated = feed.updated.unwrap().timestamp().as_second();
    assert!(updated >= before && updated <= crate::store::now(), "{updated}");
}

#[test]
fn opml_is_dated_by_the_collection() {
    let mut c = collection(ShowContent::Summary, true);
    c.updated_at = 1_800_000_000;
    let e = entries();
    let xml = opml(&view(&c, &e), &[]);
    assert!(xml.contains(&format!("<dateCreated>{}</dateCreated>", rfc822(c.created_at))), "{xml}");
}

#[test]
fn the_stylesheet_follows_the_base_url() {
    let (c, e) = (collection(ShowContent::Summary, true), entries());
    let page = html(&View { base: "https://example.org/reader", ..view(&c, &e) });
    assert!(page.contains("<link rel=\"stylesheet\" href=\"https://example.org/reader/p/style.css\">"), "{page}");
}
