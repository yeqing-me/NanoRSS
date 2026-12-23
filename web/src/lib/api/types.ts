// JSON shapes of /api/v1 (docs/design.md §9). Mirrors the Rust structs in
// src/store/* and src/web/*; the API integration tests pin these shapes.

export type View = 'all' | 'unread' | 'starred';
export type ProxyMode = 'inherit' | 'direct' | 'proxy';
export type ProxyScheme = 'http' | 'https' | 'socks5' | 'socks5h';

export interface AuthState {
  needs_setup: boolean;
  authenticated: boolean;
  username?: string;
  csrf_token?: string;
  https: boolean;
}

export interface Folder {
  id: number;
  name: string;
  position: number;
}

export interface Feed {
  id: number;
  kind: 'feed' | 'github';
  url: string;
  site_url: string | null;
  title: string;
  source_title: string;
  user_title: string | null;
  description: string | null;
  folder_id: number | null;
  proxy_mode: ProxyMode;
  proxy_id: number | null;
  enabled: boolean;
  interval_override: number | null;
  next_fetch_at: number;
  last_fetched_at: number | null;
  last_success_at: number | null;
  error_count: number;
  last_error: string | null;
  paused_reason: string | null;
  redirect_to: string | null;
  created_at: number;
  github: GithubRef | null;
  /** NodeSeek source mode and whether a sealed Cookie is stored. */
  nodeseek: NodeseekRef | null;
  /** Version of the stored site icon (see ui/FeedIcon.svelte); null: none. */
  icon: number | null;
  /** Fetch the full text of every new entry from the article's own page. */
  fulltext: boolean;
  /** This feed's own User-Agent; null follows the global setting. */
  user_agent: string | null;
  /** Keyword blacklist rules evaluated before entries are stored. */
  filter: FilterConfig;
  /** The feed's health as the server decides it; older servers leave it out (see `health()` in model/feeds.ts). */
  status?: FeedStatus;
  /** In the answer to a save: the server queued a fetch of this feed because of it. */
  refetch_scheduled?: boolean;
}

export type FeedStatus =
  | { is: 'pending' }
  | { is: 'ok' }
  | { is: 'failing'; errors: number; retry_at: number }
  | { is: 'auto_paused'; errors: number; reason: string }
  | { is: 'disabled' };

export type GithubKind = 'releases' | 'commits' | 'tags';

export interface GithubRef {
  owner: string;
  name: string;
  kind: GithubKind;
  branch: string | null;
  private: boolean;
}

export interface NodeseekRef {
  mode: 'rss' | 'web';
  has_cookie: boolean;
}

export type FilterMatch = 'contains' | 'not_contains';

export interface FilterRule {
  target: string;
  match: FilterMatch;
  value: string;
}

export interface FilterConfig {
  enabled: boolean;
  rules: FilterRule[];
}

export interface MatchedRule {
  target: string;
  match: FilterMatch;
  /** The concrete comma-separated term that matched (the whole value for not_contains). */
  matched: string;
}

export interface FilteredEntry {
  id: number;
  feed_id: number;
  feed_title: string;
  title: string;
  url: string | null;
  filtered_at: number;
  /** The rule that hid the entry; null for rows recorded before rules were stored. */
  matched_rule: MatchedRule | null;
}

export interface GithubToken {
  configured: boolean;
  last4: string | null;
  login: string | null;
  state: 'valid' | 'invalid' | 'unchecked' | null;
  validated_at: number | null;
  rate: { limit: number; remaining: number; reset_at: number } | null;
  cooldown_until: number | null;
}

export interface Enclosure {
  url: string;
  type?: string | null;
  length?: number | null;
}

export interface EntrySummary {
  id: number;
  feed_id: number;
  title: string;
  url: string | null;
  author: string | null;
  summary_text: string | null;
  published_at: number | null;
  sort_at: number;
  read: boolean;
  starred: boolean;
  enclosures: Enclosure[] | null;
}

export interface EntryDetail extends EntrySummary {
  updated_at: number | null;
  feed_title: string;
  /** Sanitised by the server; with full_html, the only fields rendered as HTML. */
  content_html: string | null;
  /** The article's own page reduced to its text, when it was fetched. */
  full_html: string | null;
  /** Fetching the full text was already tried for this entry (and found nothing better than what the feed sent). */
  fulltext_tried?: boolean;
}

export interface EntryPage {
  items: EntrySummary[];
  next_cursor: string | null;
  newest_cursor: string | null;
}

export interface Count {
  id: number;
  unread: number;
}

export interface Counters {
  unread: number;
  starred: number;
  feeds: Count[];
  folders: Count[];
}

export interface Proxy {
  id: number;
  name: string;
  scheme: ProxyScheme;
  host: string;
  port: number;
  username: string | null;
  has_password: boolean;
  feeds_using: number;
  is_default: boolean;
  updated_at: number;
}

export interface ProxyTest {
  ok: boolean;
  status: number | null;
  elapsed_ms: number;
  error: string | null;
}

export interface Settings {
  default_interval: number;
  default_proxy_id: number | null;
  retain_read_days: number;
  retain_unread_days: number;
  tombstone_days: number;
  keyboard_shortcuts: boolean;
  mark_read_on_open: boolean;
  page_size: number;
  fetch_favicons: boolean;
  /** null: the built-in one. */
  user_agent: string | null;
  /** Image hosts whose images carry the page origin as Referer instead of none. */
  referrer_whitelist: string[];
  /** What is sent while `user_agent` is null. Read-only: a PATCH must not name it. */
  default_user_agent: string;
  /** What NodeSeek feeds send when their own `user_agent` is null. Read-only. */
  nodeseek_user_agent: string;
}

/** One fetch of a feed with settings to try; nothing is saved. */
export interface FeedTest {
  ok: boolean;
  status: number | null;
  elapsed_ms: number;
  /** The network error, or what is wrong with the document; null for a plain HTTP error status. */
  error: string | null;
  user_agent: string;
}

export interface Candidate {
  url: string;
  title: string | null;
}

export interface RefreshResult {
  outcome: 'updated' | 'not_modified' | 'failed' | 'skipped';
  inserted: number;
  updated: number;
  error: string | null;
  feed: Feed;
}

export interface ImportStats {
  imported: number;
  existing: number;
  failed: { url: string; error: string }[];
}

export interface SystemStatus {
  version: string;
  started_at: number;
  db_size_bytes: number;
  https: boolean;
  fetching: number;
  /** Enabled feeds that are due: waiting for a fetch slot or being fetched. */
  queued: number;
  warnings: ('kek_in_data_dir' | 'no_https')[];
}

export interface Backup {
  file: string;
  size_bytes: number;
}

export type ShowContent = 'title' | 'summary' | 'full';

export interface Collection {
  id: number;
  slug: string;
  title: string;
  description: string | null;
  enabled: boolean;
  show_content: ShowContent;
  hide_source_urls: boolean;
  noindex: boolean;
  publish_opml: boolean;
  publish_feeds: boolean;
  max_items: number;
  feed_ids: number[];
  folder_ids: number[];
  created_at: number;
  updated_at: number;
}
