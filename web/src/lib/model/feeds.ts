// What the subscriptions page lists, picks and sends.

import type { Feed, FilterConfig, ProxyMode } from '../api/types';
import { cleanFilter, cloneFilter, sameFilter } from './filter.ts';

type Row = Pick<Feed, 'id' | 'title' | 'url' | 'folder_id' | 'enabled' | 'error_count' | 'status'>;

/**
 * A feed's health in one word, for the feeds table's state column; `reason` is what the line under the name adds
 * (the server's error in its own words, or why fetching stopped). The server's pause reason is a fixed English
 * string: the known form becomes a count, anything else is kept verbatim. A server that says the health itself
 * (`status`) is followed; for one that does not, it is worked out from the fields.
 */
export type Health =
  | { is: 'ok' }
  | { is: 'pending' }
  | { is: 'failed'; times: number; reason: string }
  | { is: 'paused'; after: number | null; reason: string }
  | { is: 'disabled' };

type HealthOf = Pick<Feed, 'enabled' | 'paused_reason' | 'error_count' | 'last_error' | 'last_success_at' | 'status'>;

const AUTO_PAUSED = /^paused after (\d+) consecutive failures$/;
function paused(reason: string, errors: number | null): Health {
  const m = AUTO_PAUSED.exec(reason);
  if (m) return { is: 'paused', after: Number(m[1]), reason: '' };
  return reason ? { is: 'paused', after: null, reason } : { is: 'paused', after: errors, reason: '' };
}

export function health(f: HealthOf): Health {
  const s = f.status;
  if (s) {
    switch (s.is) {
      case 'ok':
      case 'pending':
      case 'disabled':
        return { is: s.is };
      case 'failing':
        return { is: 'failed', times: s.errors, reason: f.last_error ?? '' };
      case 'auto_paused':
        return paused(s.reason, s.errors);
    }
  }
  if (!f.enabled) return f.paused_reason ? paused(f.paused_reason, null) : { is: 'disabled' };
  if (f.error_count > 0) return { is: 'failed', times: f.error_count, reason: f.last_error ?? '' };
  return f.last_success_at == null ? { is: 'pending' } : { is: 'ok' };
}

/** Paused, or its last fetch failed. */
export const hasProblem = (f: Pick<Feed, 'enabled' | 'error_count' | 'status'>): boolean =>
  f.status ? f.status.is === 'failing' || f.status.is === 'auto_paused' || f.status.is === 'disabled' : !f.enabled || f.error_count > 0;

/** The group a feed is listed under: its folder's id, or 'none'. */
export const groupKey = (f: Pick<Feed, 'folder_id'>): string => (f.folder_id == null ? 'none' : String(f.folder_id));

/** The feeds that have a problem right now: what the problems tab starts from when it is chosen. */
export const problemIds = (feeds: readonly Row[]): Set<number> => new Set(feeds.filter(hasProblem).map((f) => f.id));

export interface Shown {
  query: string;
  /** 'all', 'none' (no folder) or a folder id */
  folder: string;
  /**
   * `null` lists every feed. A set is the problems tab: the feeds that had a problem when it was chosen. One that
   * recovers keeps its row, now saying it is fine, instead of leaving while it is being worked on; one that
   * breaks meanwhile joins.
   */
  kept: ReadonlySet<number> | null;
}

export function shown<F extends Row>(feeds: readonly F[], by: Shown): F[] {
  const q = by.query.trim().toLowerCase();
  return feeds.filter(
    (f) =>
      (!by.kept || by.kept.has(f.id) || hasProblem(f)) &&
      (by.folder === 'all' || groupKey(f) === by.folder) &&
      (!q || f.title.toLowerCase().includes(q) || f.url.toLowerCase().includes(q)),
  );
}

export function bucketFeeds<F extends Pick<Feed, 'folder_id'>>(feeds: readonly F[]): Map<number | null, F[]> {
  const buckets = new Map<number | null, F[]>();
  for (const feed of feeds) {
    const bucket = buckets.get(feed.folder_id);
    if (bucket) bucket.push(feed);
    else buckets.set(feed.folder_id, [feed]);
  }
  return buckets;
}

/** The page's groups: one per folder, in the folders' order, then the feeds without one. */
export function grouped<F extends Pick<Feed, 'folder_id'>>(
  folders: readonly { id: number; name: string }[],
  feeds: readonly F[],
  none: string,
): { key: string; name: string; feeds: F[] }[] {
  const buckets = bucketFeeds(feeds);
  return [
    ...folders.map(({ id, name }) => ({ key: String(id), name, feeds: buckets.get(id) ?? [] })),
    { key: 'none', name: none, feeds: buckets.get(null) ?? [] },
  ];
}

/**
 * The picked feeds the page no longer shows. They stop being picked: a bulk action never reaches a row the user
 * cannot see.
 */
export const hidden = (picked: Readonly<Record<number, boolean>>, list: readonly { id: number }[]): number[] => {
  const on = new Set(list.map((f) => f.id));
  return Object.keys(picked)
    .map(Number)
    .filter((id) => !on.has(id));
};

/* ---------- a network choice, a folder choice ---------- */

/** The value of a network dropdown: inherit, direct, or 'p' + the proxy's id. */
export const networkValue = (mode: ProxyMode, id: number | null): string => (mode === 'proxy' ? `p${id}` : mode);

export function network(v: string): { proxy_mode: ProxyMode; proxy_id: number | null } {
  return v.startsWith('p') ? { proxy_mode: 'proxy', proxy_id: Number(v.slice(1)) } : { proxy_mode: v as ProxyMode, proxy_id: null };
}

/** The value of a folder dropdown: '' is no folder. */
export const folderId = (v: string): number | null => (v ? Number(v) : null);

/* ---------- the editor's form ---------- */

export interface FeedForm {
  url: string;
  /** '' uses the feed's own title */
  title: string;
  folder: string;
  net: string;
  /** minutes; null is adaptive (the server follows how often the feed updates), 0 a fixed interval not yet typed in */
  interval: number | null;
  enabled: boolean;
  fulltext: boolean;
  /** '' follows the global User-Agent */
  ua: string;
  filter: FilterConfig;
}

export function feedForm(f: Feed): FeedForm {
  return {
    url: f.url,
    title: f.user_title ?? '',
    folder: f.folder_id == null ? '' : String(f.folder_id),
    net: networkValue(f.proxy_mode, f.proxy_id),
    interval: f.interval_override ? f.interval_override / 60 : null,
    enabled: f.enabled,
    fulltext: f.fulltext,
    ua: f.user_agent ?? '',
    filter: cloneFilter(f.filter),
  };
}

/** The interval box of the editor: adaptive (`null`, switched off) or fixed (a number, 0 while the box is empty). The one source of truth. */
export const intervalFixed = (form: Pick<FeedForm, 'interval'>): boolean => form.interval != null;

/** Switching between adaptive and fixed: a fixed interval starts from the default one (seconds), in minutes. */
export const intervalFor = (fixed: boolean, defaultSeconds: number | undefined): number | null =>
  fixed ? Math.max(1, Math.round((defaultSeconds ?? 3600) / 60)) : null;

/** The form as it is sent: the address and the User-Agent without the spaces around them. */
export const trimmed = (form: FeedForm): FeedForm => ({
  ...form,
  url: form.url.trim(),
  ua: form.ua.trim(),
  filter: cleanFilter(form.filter),
});

/** The address was changed. A GitHub feed's address is the repository's and a NodeSeek feed's is the driver's. */
export const moved = (sent: FeedForm, was: Feed): boolean => !was.github && !was.nodeseek && sent.url !== was.url;

/**
 * The body of `PATCH /feeds/{id}` for a trimmed form: only what differs from `was`. A field the user did not touch is
 * not named, so a save never overwrites what changed on the server meanwhile (a feed paused after repeated failures
 * stays paused when only its title is edited), and an untouched route or User-Agent does not make the server refetch.
 * A route is named whole: the server takes `proxy_id` only together with `proxy_mode`. The address is only named when
 * it moved.
 */
export function feedPatch(sent: FeedForm, was: Feed): Record<string, unknown> {
  const patch: Record<string, unknown> = {};
  const title = sent.title.trim() || null;
  if (title !== (was.user_title || null)) patch.title = title;
  const folder = folderId(sent.folder);
  if (folder !== was.folder_id) patch.folder_id = folder;
  if (sent.net !== networkValue(was.proxy_mode, was.proxy_id)) Object.assign(patch, network(sent.net));
  if (sent.enabled !== was.enabled) patch.enabled = sent.enabled;
  const minutes = Number(sent.interval) || 0;
  const interval = minutes ? minutes * 60 : null;
  if (interval !== (was.interval_override || null)) patch.interval = interval;
  if (sent.fulltext !== was.fulltext) patch.fulltext = sent.fulltext;
  if (sent.ua !== (was.user_agent ?? '')) patch.user_agent = sent.ua || null;
  if (!sameFilter(sent.filter, was.filter)) patch.filter = sent.filter;
  if (moved(sent, was)) patch.url = sent.url;
  return patch;
}

/** A save the server answers by fetching the feed at once: a new address, route or User-Agent, or a resumed feed. */
export const refetches = (sent: FeedForm, was: Feed): boolean =>
  moved(sent, was) ||
  (sent.enabled && !was.enabled) ||
  sent.net !== networkValue(was.proxy_mode, was.proxy_id) ||
  sent.ua !== (was.user_agent ?? '') ||
  !sameFilter(sent.filter, was.filter);

/** Whether to follow the fetch a save started: the server says so when it can, else it is worked out from the form. */
export const followsSave = (saved: Pick<Feed, 'refetch_scheduled'>, sent: FeedForm, was: Feed): boolean => saved.refetch_scheduled ?? refetches(sent, was);

/** What a test fetch tries: the form's address (a GitHub or NodeSeek feed keeps its own), network and User-Agent. Nothing is saved. */
export const testBody = (form: FeedForm, f: Feed): Record<string, unknown> => ({
  ...(f.github || f.nodeseek ? {} : { url: form.url.trim() }),
  ...network(form.net),
  user_agent: form.ua.trim() || null,
});

/**
 * "Subscribe again" after unsubscribing: one `POST /feeds` with the address, folder (if it still exists), route,
 * title and every setting the feed had. A paused feed comes back paused (the server then does not fetch it).
 */
export function resubscription(f: Feed, folderExists: boolean): Record<string, unknown> {
  return {
    url: f.url,
    folder_id: folderExists ? f.folder_id : null,
    proxy_mode: f.proxy_mode,
    proxy_id: f.proxy_id,
    title: f.user_title,
    user_agent: f.user_agent,
    fulltext: f.fulltext,
    interval: f.interval_override,
    enabled: f.enabled,
    filter: f.filter,
  };
}
