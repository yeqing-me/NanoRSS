//! Per-feed keyword filter (docs/design.md §4.4): blacklist rules evaluated before an entry is stored.
//!
//! Each rule picks a target field and whether its boolean expression must match (`contains`) or not
//! (`not_contains`). Values are comma-separated alternatives (OR); a segment with boolean syntax (`and` / `or`,
//! parentheses, or quotes) is an expression, otherwise a literal keyword keeps its internal spaces. Expressions
//! support `and` / `or` (case-insensitive), parentheses, and single- or double-quoted keywords; matching is
//! case-insensitive substring matching. A rule hit hides the entry.

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

pub const MAX_RULES: usize = 50;
pub const MAX_EXPR_CHARS: usize = 1024;
const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FilterOp {
    Contains,
    NotContains,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FilterRule {
    pub target: String,
    #[serde(rename = "match")]
    pub op: FilterOp,
    pub value: String,
}

/// The concrete part of a rule that hid an entry, shown on the Filtered page.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MatchedRule {
    pub target: String,
    #[serde(rename = "match")]
    pub op: FilterOp,
    pub matched: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FilterConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub rules: Vec<FilterRule>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    TitleContent,
    Title,
    Content,
    Author,
    Url,
    GithubRepo,
    GithubKind,
    GithubBranch,
}

impl Target {
    fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "title_content" => Self::TitleContent,
            "title" => Self::Title,
            "content" => Self::Content,
            "author" => Self::Author,
            "url" => Self::Url,
            "github_repo" => Self::GithubRepo,
            "github_kind" => Self::GithubKind,
            "github_branch" => Self::GithubBranch,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Expr {
    Term(String),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

impl Expr {
    fn eval(&self, text: &str) -> bool {
        match self {
            Self::Term(term) => text.contains(term),
            Self::And(a, b) => a.eval(text) && b.eval(text),
            Self::Or(a, b) => a.eval(text) || b.eval(text),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token {
    LParen,
    RParen,
    And,
    Or,
    Word,
}

struct Lexer<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
}

impl<'a> Lexer<'a> {
    fn new(input: &'a str) -> Self {
        Self { chars: input.chars().peekable() }
    }

    fn next_token(&mut self) -> Result<Option<(Token, String)>, String> {
        let Some(&c) = self.chars.peek() else { return Ok(None) };
        if c.is_whitespace() {
            self.chars.next();
            return self.next_token();
        }
        if c == '(' || c == ')' {
            self.chars.next();
            return Ok(Some((if c == '(' { Token::LParen } else { Token::RParen }, String::new())));
        }
        if c == '\'' || c == '"' {
            let quote = self.chars.next().expect("peeked");
            let mut word = String::new();
            let mut closed = false;
            while let Some(ch) = self.chars.next() {
                if ch == quote {
                    closed = true;
                    break;
                }
                if ch == '\\' {
                    let Some(escaped) = self.chars.next() else {
                        return Err("unterminated escape in keyword".into());
                    };
                    word.push(escaped);
                } else {
                    word.push(ch);
                }
            }
            if !closed {
                return Err("unterminated quoted keyword".into());
            }
            if word.trim().is_empty() {
                return Err("empty keyword".into());
            }
            return Ok(Some((Token::Word, word.to_lowercase())));
        }
        let mut word = String::new();
        while let Some(&ch) = self.chars.peek() {
            if ch.is_whitespace() || matches!(ch, '(' | ')' | '\'' | '"') {
                break;
            }
            word.push(ch);
            self.chars.next();
        }
        if word.eq_ignore_ascii_case("and") {
            return Ok(Some((Token::And, String::new())));
        }
        if word.eq_ignore_ascii_case("or") {
            return Ok(Some((Token::Or, String::new())));
        }
        Ok(Some((Token::Word, word.to_lowercase())))
    }
}

struct Parser {
    tokens: Vec<(Token, String)>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos).map(|(t, _)| t)
    }

    fn take(&mut self) -> Option<(Token, String)> {
        let token = self.tokens.get(self.pos).cloned();
        if token.is_some() {
            self.pos += 1;
        }
        token
    }

    fn parse_or(&mut self, depth: usize) -> Result<Expr, String> {
        if depth > MAX_DEPTH {
            return Err("expression is nested too deeply".into());
        }
        let mut left = self.parse_and(depth)?;
        while self.peek() == Some(&Token::Or) {
            self.pos += 1;
            let right = self.parse_and(depth)?;
            left = Expr::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self, depth: usize) -> Result<Expr, String> {
        let mut left = self.parse_primary(depth)?;
        while self.peek() == Some(&Token::And) {
            self.pos += 1;
            let right = self.parse_primary(depth)?;
            left = Expr::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_primary(&mut self, depth: usize) -> Result<Expr, String> {
        match self.take() {
            Some((Token::Word, word)) => Ok(Expr::Term(word)),
            Some((Token::LParen, _)) => {
                let expr = self.parse_or(depth + 1)?;
                if self.take().map(|(t, _)| t) != Some(Token::RParen) {
                    return Err("missing closing parenthesis".into());
                }
                Ok(expr)
            }
            Some((Token::RParen, _)) => Err("unexpected ')'".into()),
            Some((Token::And | Token::Or, _)) => Err("expected a keyword".into()),
            None => Err("expected a keyword".into()),
        }
    }
}

/// Parse a boolean keyword expression; keywords are lower-cased for case-insensitive matching.
fn parse_expr(input: &str) -> Result<Expr, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("expression is empty".into());
    }
    if input.chars().count() > MAX_EXPR_CHARS {
        return Err(format!("expression must be at most {MAX_EXPR_CHARS} characters"));
    }
    let mut lexer = Lexer::new(input);
    let mut tokens = Vec::new();
    while let Some(token) = lexer.next_token()? {
        tokens.push(token);
    }
    let mut parser = Parser { tokens, pos: 0 };
    let expr = parser.parse_or(0)?;
    if parser.pos != parser.tokens.len() {
        return Err("unexpected token after expression".into());
    }
    Ok(expr)
}

/// Split a comma-separated rule value outside quotes.
fn split_terms(input: &str) -> Result<Vec<&str>, String> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quote: Option<char> = None;
    let mut chars = input.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' {
                if chars.next().is_none() {
                    return Err("unterminated escape in keyword".into());
                }
            } else if ch == q {
                quote = None;
            }
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
        } else if ch == ',' {
            parts.push(&input[start..i]);
            start = i + ch.len_utf8();
        }
    }
    if quote.is_some() {
        return Err("unterminated quoted keyword".into());
    }
    parts.push(&input[start..]);
    Ok(parts)
}

/// Whether a comma segment needs the strict boolean expression parser.
fn has_boolean_syntax(segment: &str) -> bool {
    if segment.chars().any(|c| matches!(c, '(' | ')' | '\'' | '"')) {
        return true;
    }
    segment.split_whitespace().any(|word| word.eq_ignore_ascii_case("and") || word.eq_ignore_ascii_case("or"))
}

/// Parse a rule value into comma-separated OR alternatives, keeping each segment's original spelling.
fn parse_filter_segments(input: &str) -> Result<Vec<(Expr, String)>, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("expression is empty".into());
    }
    if input.chars().count() > MAX_EXPR_CHARS {
        return Err(format!("expression must be at most {MAX_EXPR_CHARS} characters"));
    }
    let mut terms = Vec::new();
    for part in split_terms(input)? {
        let segment = part.trim();
        if segment.is_empty() {
            return Err("empty keyword".into());
        }
        let expr = if has_boolean_syntax(segment) { parse_expr(segment)? } else { Expr::Term(segment.to_lowercase()) };
        terms.push((expr, segment.to_owned()));
    }
    if terms.is_empty() {
        return Err("expression is empty".into());
    }
    Ok(terms)
}

#[derive(Debug, Clone)]
struct CompiledSegment {
    expr: Expr,
    text: String,
}

fn compile_rule(rule: &FilterRule) -> Result<(Target, FilterOp, Vec<CompiledSegment>), String> {
    let target = Target::parse(rule.target.trim()).ok_or_else(|| format!("unknown target: {}", rule.target))?;
    let segments =
        parse_filter_segments(&rule.value)?.into_iter().map(|(expr, text)| CompiledSegment { expr, text }).collect();
    Ok((target, rule.op, segments))
}

/// Trim comma-separated terms and remove duplicates case-insensitively, keeping first occurrence order.
/// Malformed or empty segments are left untouched so validation still reports them.
pub fn dedupe_config(config: &mut FilterConfig) {
    for rule in &mut config.rules {
        rule.value = normalize_value(&rule.value);
    }
}

fn normalize_value(input: &str) -> String {
    let input = input.trim();
    let Ok(parts) = split_terms(input) else { return input.to_owned() };
    let mut seen = std::collections::HashSet::new();
    let mut kept = Vec::new();
    for part in parts {
        let segment = part.trim();
        if segment.is_empty() {
            return input.to_owned();
        }
        if seen.insert(segment.to_lowercase()) {
            kept.push(segment);
        }
    }
    kept.join(",")
}

/// Validate a filter config from the management API.
pub fn validate_config(config: &FilterConfig) -> Result<(), String> {
    if config.rules.len() > MAX_RULES {
        return Err(format!("at most {MAX_RULES} rules are allowed"));
    }
    for (i, rule) in config.rules.iter().enumerate() {
        compile_rule(rule).map_err(|e| format!("rule {}: {e}", i + 1))?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct CompiledRule {
    rule: FilterRule,
    target: Target,
    op: FilterOp,
    segments: Vec<CompiledSegment>,
}

#[derive(Debug, Clone)]
pub struct CompiledFilter {
    rules: Vec<CompiledRule>,
    github_repo: Option<String>,
    github_kind: Option<String>,
    github_branch: Option<String>,
}

/// The fields a filter evaluates against for one entry.
pub struct FilterFields<'a> {
    pub title: &'a str,
    pub content_html: Option<&'a str>,
    pub summary_text: Option<&'a str>,
    pub author: Option<&'a str>,
    pub url: Option<&'a str>,
}

impl CompiledFilter {
    #[cfg(test)]
    pub fn matches(&self, fields: &FilterFields<'_>) -> bool {
        self.matched_rule(fields).is_some()
    }

    /// The first rule that hides this entry, in rule order, with the concrete segment that matched.
    pub fn matched_rule(&self, fields: &FilterFields<'_>) -> Option<MatchedRule> {
        let mut content: Option<String> = None;
        let mut combined: Option<String> = None;
        for rule in &self.rules {
            let eval = |segment: &CompiledSegment, content: &mut Option<String>, combined: &mut Option<String>| {
                eval_target(rule.target, &segment.expr, fields, self, content, combined)
            };
            let matched = match rule.op {
                FilterOp::Contains => rule
                    .segments
                    .iter()
                    .find(|segment| eval(segment, &mut content, &mut combined))
                    .map(|segment| segment.text.clone()),
                FilterOp::NotContains => {
                    let any = rule.segments.iter().any(|segment| eval(segment, &mut content, &mut combined));
                    (!any).then(|| rule.rule.value.clone())
                }
            };
            if let Some(matched) = matched {
                return Some(MatchedRule { target: rule.rule.target.trim().to_owned(), op: rule.op, matched });
            }
        }
        None
    }
}

fn eval_target(
    target: Target,
    expr: &Expr,
    fields: &FilterFields<'_>,
    filter: &CompiledFilter,
    content: &mut Option<String>,
    combined: &mut Option<String>,
) -> bool {
    match target {
        Target::TitleContent => {
            let text = combined.get_or_insert_with(|| {
                format!("{}\n{}", fields.title.to_lowercase(), content_text(fields).to_lowercase())
            });
            expr.eval(text)
        }
        Target::Title => expr.eval(&fields.title.to_lowercase()),
        Target::Content => {
            let text = content.get_or_insert_with(|| content_text(fields).to_lowercase());
            expr.eval(text)
        }
        Target::Author => expr.eval(&fields.author.unwrap_or_default().to_lowercase()),
        Target::Url => expr.eval(&fields.url.unwrap_or_default().to_lowercase()),
        Target::GithubRepo => expr.eval(filter.github_repo.as_deref().unwrap_or_default()),
        Target::GithubKind => expr.eval(filter.github_kind.as_deref().unwrap_or_default()),
        Target::GithubBranch => expr.eval(filter.github_branch.as_deref().unwrap_or_default()),
    }
}

fn content_text(fields: &FilterFields<'_>) -> String {
    if let Some(html) = fields.content_html.filter(|h| !h.trim().is_empty()) {
        return crate::feed::sanitize::text_unbounded(html, usize::MAX);
    }
    fields.summary_text.unwrap_or_default().to_owned()
}

/// Load and compile the feed's active filter. Disabled feeds and invalid stored rules return `None`.
pub fn load(conn: &Connection, feed_id: i64) -> anyhow::Result<Option<CompiledFilter>> {
    let row: Option<(bool, String)> = conn
        .query_row("SELECT filter_enabled, filter_rules FROM feeds WHERE id = ?1", [feed_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let Some((enabled, rules_json)) = row else { return Ok(None) };
    if !enabled {
        return Ok(None);
    }
    let rules: Vec<FilterRule> = match serde_json::from_str(&rules_json) {
        Ok(rules) => rules,
        Err(e) => {
            tracing::warn!(feed = feed_id, error = %e, "ignoring unreadable keyword filter");
            return Ok(None);
        }
    };
    let mut compiled = Vec::new();
    for rule in rules {
        match compile_rule(&rule) {
            Ok((target, op, segments)) => compiled.push(CompiledRule { rule, target, op, segments }),
            Err(e) => tracing::warn!(feed = feed_id, error = %e, "ignoring invalid keyword filter rule"),
        }
    }
    if compiled.is_empty() {
        return Ok(None);
    }
    let github: Option<(String, String, String, Option<String>)> = conn
        .query_row(
            "SELECT r.owner, r.name, s.kind, s.branch
             FROM github_sources s JOIN github_repos r ON r.id = s.repo_id WHERE s.feed_id = ?1",
            [feed_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let (github_repo, github_kind, github_branch) = match github {
        Some((owner, name, kind, branch)) => (
            Some(format!("{owner}/{name}").to_lowercase()),
            Some(kind.to_lowercase()),
            branch.map(|b| b.to_lowercase()),
        ),
        None => (None, None, None),
    };
    Ok(Some(CompiledFilter { rules: compiled, github_repo, github_kind, github_branch }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segments(expr: &str) -> Vec<CompiledSegment> {
        parse_filter_segments(expr).unwrap().into_iter().map(|(expr, text)| CompiledSegment { expr, text }).collect()
    }

    fn hit(expr: &str, text: &str) -> bool {
        let compiled = CompiledFilter {
            rules: vec![CompiledRule {
                rule: FilterRule { target: "title".into(), op: FilterOp::Contains, value: expr.into() },
                target: Target::Title,
                op: FilterOp::Contains,
                segments: segments(expr),
            }],
            github_repo: None,
            github_kind: None,
            github_branch: None,
        };
        compiled.matches(&FilterFields { title: text, content_html: None, summary_text: None, author: None, url: None })
    }

    #[test]
    fn expressions_match_keywords_case_insensitively() {
        assert!(hit("广告", "这是一条广告贴"));
        assert!(!hit("广告", "普通帖子"));
        assert!(hit("广告 and vps", "广告：便宜 VPS"));
        assert!(!hit("广告 and vps", "只有广告"));
        assert!(hit("广告 or 推广", "推广内容"));
        assert!(hit("广告 or 推广", "广告内容"));
        assert!(hit("(VPS OR 服务器) and 广告", "服务器广告"));
        assert!(hit("(VPS OR 服务器) and 广告", "vps 广告"));
        assert!(!hit("(VPS OR 服务器) and 广告", "服务器评测"));
        assert!(hit("'and' and 'or'", "and or"));
        assert!(hit("广告 and 推广 and aff", "广告 推广 aff"));
    }

    #[test]
    fn title_content_matches_in_either_field_and_across_both() {
        let compiled = CompiledFilter {
            rules: vec![CompiledRule {
                rule: FilterRule {
                    target: "title_content".into(),
                    op: FilterOp::Contains,
                    value: "广告 and vps".into(),
                },
                target: Target::TitleContent,
                op: FilterOp::Contains,
                segments: segments("广告 and vps"),
            }],
            github_repo: None,
            github_kind: None,
            github_branch: None,
        };
        let fields = |title, content: &'static str| FilterFields {
            title,
            content_html: Some(content),
            summary_text: None,
            author: None,
            url: None,
        };
        assert!(compiled.matches(&fields("广告帖", "<p>便宜 vps</p>")));
        assert!(compiled.matches(&fields("普通帖", "<p>广告和 vps</p>")));
        assert!(!compiled.matches(&fields("广告帖", "<p>普通内容</p>")));
        assert!(!compiled.matches(&fields("普通帖", "<p>没有关键词</p>")));
    }

    #[test]
    fn matched_rule_reports_the_specific_comma_term() {
        let compiled = CompiledFilter {
            rules: vec![CompiledRule {
                rule: FilterRule {
                    target: "title_content".into(),
                    op: FilterOp::Contains,
                    value: "NQ,NodeQuality,TQ,留档".into(),
                },
                target: Target::TitleContent,
                op: FilterOp::Contains,
                segments: segments("NQ,NodeQuality,TQ,留档"),
            }],
            github_repo: None,
            github_kind: None,
            github_branch: None,
        };
        let fields = FilterFields {
            title: "出一个 NodeQuality 小鸡",
            content_html: None,
            summary_text: None,
            author: None,
            url: None,
        };
        let matched = compiled.matched_rule(&fields).expect("matched");
        assert_eq!(matched.target, "title_content");
        assert_eq!(matched.matched, "NodeQuality");
    }

    #[test]
    fn title_content_is_a_valid_rule_target() {
        let config = FilterConfig {
            enabled: true,
            rules: vec![FilterRule { target: "title_content".into(), op: FilterOp::Contains, value: "广告".into() }],
        };
        assert!(validate_config(&config).is_ok());
    }

    #[test]
    fn comma_separated_terms_are_or_alternatives_and_phrases_keep_spaces() {
        assert!(hit("广告,vps", "便宜 vps"));
        assert!(hit("广告, vps", "这是一条广告"));
        assert!(!hit("广告,vps", "普通帖子"));
        assert!(hit("出 BageVM,收 115网盘", "长期出 BageVM 机器"));
        assert!(hit("Apple ID", "出售 Apple ID 成品号"));
        assert!(hit("广告 and vps, 推广", "推广内容"));
        assert!(hit("广告 and vps, 推广", "广告 vps"));
        assert!(!hit("广告 and vps, 推广", "广告内容"));
        assert!(hit("'广告, vps'", "广告, vps 专用"));
    }

    #[test]
    fn malformed_comma_segments_are_rejected() {
        for bad in ["广告,", ",广告", "广告,,vps", "广告, vps and", "广告 and, vps", "广告, 'unterminated"]
        {
            assert!(parse_filter_segments(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn dedupe_trims_and_removes_case_insensitive_duplicates_in_order() {
        let mut config = FilterConfig {
            enabled: true,
            rules: vec![FilterRule {
                target: "title".into(),
                op: FilterOp::Contains,
                value: " 广告 , vps, 广告, 收Zouter, 收zouter, 'a,b', 'A,B', 出 BageVM ".into(),
            }],
        };
        dedupe_config(&mut config);
        assert_eq!(config.rules[0].value, "广告,vps,收Zouter,'a,b',出 BageVM");
        assert_eq!(normalize_value("广告, "), "广告,");
        assert_eq!(normalize_value(""), "");
    }

    #[test]
    fn quotes_keep_operators_and_spaces_as_keywords() {
        assert!(hit("'and'", "this and that"));
        assert!(hit("\"hello world\"", "say hello world"));
        assert!(!hit("\"hello world\"", "hello there"));
        assert!(hit("'it\\'s'", "it's fine"));
    }

    #[test]
    fn malformed_expressions_are_rejected() {
        for bad in
            ["", "   ", "广告 vps", "广告 and", "and 广告", "(广告", "广告)", "()", "'unterminated", "\"\"", "''"]
        {
            assert!(parse_expr(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn not_contains_inverts_the_expression_and_any_rule_hides() {
        let compiled = CompiledFilter {
            rules: vec![
                CompiledRule {
                    rule: FilterRule { target: "title".into(), op: FilterOp::NotContains, value: "广告".into() },
                    target: Target::Title,
                    op: FilterOp::NotContains,
                    segments: segments("广告"),
                },
                CompiledRule {
                    rule: FilterRule { target: "author".into(), op: FilterOp::Contains, value: "bot".into() },
                    target: Target::Author,
                    op: FilterOp::Contains,
                    segments: segments("bot"),
                },
            ],
            github_repo: None,
            github_kind: None,
            github_branch: None,
        };
        let fields = |title, author| FilterFields { title, content_html: None, summary_text: None, author, url: None };
        assert!(compiled.matches(&fields("普通贴", Some("alice"))));
        assert!(!compiled.matches(&fields("广告", Some("alice"))));
        assert!(compiled.matches(&fields("广告", Some("bot"))));
    }

    #[test]
    fn config_validation_checks_targets_rules_and_lengths() {
        let ok = FilterConfig {
            enabled: true,
            rules: vec![FilterRule { target: "title".into(), op: FilterOp::Contains, value: "广告".into() }],
        };
        assert!(validate_config(&ok).is_ok());
        let bad_target = FilterConfig {
            enabled: true,
            rules: vec![FilterRule { target: "nope".into(), op: FilterOp::Contains, value: "广告".into() }],
        };
        assert!(validate_config(&bad_target).is_err());
        let bad_expr = FilterConfig {
            enabled: true,
            rules: vec![FilterRule { target: "title".into(), op: FilterOp::Contains, value: "广告 and".into() }],
        };
        assert!(validate_config(&bad_expr).is_err());
        let too_many = FilterConfig {
            enabled: true,
            rules: vec![
                FilterRule { target: "title".into(), op: FilterOp::Contains, value: "a".into() };
                MAX_RULES + 1
            ],
        };
        assert!(validate_config(&too_many).is_err());
    }
}
