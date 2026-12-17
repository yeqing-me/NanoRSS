import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { Feed } from '../api/types';
import {
  feedForm,
  feedPatch,
  folderId,
  groupKey,
  grouped,
  hasProblem,
  health,
  hidden,
  intervalFixed,
  intervalFor,
  moved,
  network,
  networkValue,
  bucketFeeds,
  problemIds,
  followsSave,
  refetches,
  resubscription,
  shown,
  testBody,
  trimmed,
} from './feeds.ts';

const feed = (id: number, over: Partial<{ title: string; url: string; folder_id: number | null; enabled: boolean; error_count: number }> = {}) => ({
  id,
  title: `Feed ${id}`,
  url: `https://example.test/${id}.xml`,
  folder_id: null,
  enabled: true,
  error_count: 0,
  ...over,
});
const ids = (list: { id: number }[]): number[] => list.map((f) => f.id);
const all = { query: '', folder: 'all', kept: null };

test('a problem is a paused feed or one whose last fetch failed', () => {
  assert.equal(hasProblem(feed(1)), false);
  assert.equal(hasProblem(feed(1, { enabled: false })), true);
  assert.equal(hasProblem(feed(1, { error_count: 3 })), true);
});

test('the problems tab starts from the feeds that have a problem when it is chosen', () => {
  const feeds = [feed(1), feed(2, { error_count: 1 }), feed(3, { enabled: false })];
  const kept = problemIds(feeds);
  assert.deepEqual([...kept], [2, 3]);
  assert.deepEqual(ids(shown(feeds, { ...all, kept })), [2, 3]);
});

test('a feed that recovers while the problems tab is open keeps its row', () => {
  const kept = problemIds([feed(1), feed(2, { error_count: 1 }), feed(3, { enabled: false })]);
  // 2 was refreshed and 3 resumed: both are fine now
  const now = [feed(1), feed(2), feed(3)];
  assert.deepEqual(ids(shown(now, { ...all, kept })), [2, 3]);
  // choosing the tab again starts over from what is broken now
  assert.deepEqual(ids(shown(now, { ...all, kept: problemIds(now) })), []);
});

test('a feed that breaks while the problems tab is open joins the list', () => {
  const kept = problemIds([feed(1), feed(2, { error_count: 1 })]);
  assert.deepEqual(ids(shown([feed(1, { error_count: 1 }), feed(2, { error_count: 1 })], { ...all, kept })), [1, 2]);
});

test('an unsubscribed feed leaves the problems tab with the rest of the lists', () => {
  const kept = problemIds([feed(1, { error_count: 1 }), feed(2, { error_count: 1 })]);
  assert.deepEqual(ids(shown([feed(2, { error_count: 1 })], { ...all, kept })), [2]);
});

test('the folder filter and the search box narrow whichever tab is open', () => {
  const rust = feed(1, { folder_id: 7, title: 'Rust Blog' });
  const weekly = feed(3, { title: 'Weekly', url: 'https://rust.example.test/feed' });
  const feeds = [rust, feed(2, { folder_id: 7, title: 'Go Blog', error_count: 2 }), weekly];
  assert.equal(groupKey(rust), '7');
  assert.equal(groupKey(weekly), 'none');
  assert.deepEqual(ids(shown(feeds, { ...all, folder: '7' })), [1, 2]);
  assert.deepEqual(ids(shown(feeds, { ...all, folder: 'none' })), [3]);
  // the query matches the title or the address, in any case, ignoring the spaces around it
  assert.deepEqual(ids(shown(feeds, { ...all, query: '  RUST ' })), [1, 3]);
  assert.deepEqual(ids(shown(feeds, { query: 'blog', folder: '7', kept: problemIds(feeds) })), [2]);
});

/* ---------- grouping and picking ---------- */

test('groups follow the order of the folders, then the feeds without one', () => {
  const feeds = [feed(1, { folder_id: 7 }), feed(2), feed(3, { folder_id: 5 }), feed(4, { folder_id: 7 }), feed(5, { folder_id: 8 }), feed(6)];
  const buckets = bucketFeeds(feeds);
  assert.deepEqual(ids(buckets.get(8)!), [5]);
  assert.equal(buckets.has(9), false);
  const g = grouped([{ id: 5, name: 'Design' }, { id: 7, name: 'Tech' }, { id: 9, name: 'Empty' }], feeds, 'No folder');
  assert.deepEqual(g.map((x) => [x.key, x.name, ids(x.feeds)]), [
    ['5', 'Design', [3]],
    ['7', 'Tech', [1, 4]],
    ['9', 'Empty', []],
    ['none', 'No folder', [2, 6]],
  ]);
});

test('a picked feed that the filters hide is no longer picked', () => {
  assert.deepEqual(hidden({ 1: true, 2: true, 3: true }, [feed(2), feed(4)]), [1, 3]);
  assert.deepEqual(hidden({}, [feed(2)]), []);
});

/* ---------- the editor's form ---------- */

const stored = (over: Partial<Feed> = {}): Feed => ({
  id: 1,
  kind: 'feed',
  url: 'https://example.test/feed.xml',
  site_url: null,
  title: 'Example',
  source_title: 'Example',
  user_title: null,
  description: null,
  folder_id: null,
  proxy_mode: 'inherit',
  proxy_id: null,
  enabled: true,
  interval_override: null,
  next_fetch_at: 0,
  last_fetched_at: null,
  last_success_at: null,
  error_count: 0,
  last_error: null,
  paused_reason: null,
  redirect_to: null,
  created_at: 0,
  github: null,
  nodeseek: null,
  icon: null,
  fulltext: false,
  user_agent: null,
  filter: { enabled: false, rules: [] },
  ...over,
});
const repo = { owner: 'example-org', name: 'fastq', kind: 'releases' as const, branch: null, private: false };

test('a network choice converts both ways', () => {
  assert.equal(networkValue('inherit', null), 'inherit');
  assert.equal(networkValue('direct', null), 'direct');
  assert.equal(networkValue('proxy', 4), 'p4');
  assert.deepEqual(network('p4'), { proxy_mode: 'proxy', proxy_id: 4 });
  assert.deepEqual(network('direct'), { proxy_mode: 'direct', proxy_id: null });
  assert.equal(folderId(''), null);
  assert.equal(folderId('7'), 7);
});

test('the editor shows what the feed has: its own title or none, minutes, the route as a choice', () => {
  assert.deepEqual(feedForm(stored()), {
    url: 'https://example.test/feed.xml',
    title: '',
    folder: '',
    net: 'inherit',
    interval: null,
    enabled: true,
    fulltext: false,
    ua: '',
    filter: { enabled: false, rules: [] },
  });
  const f = stored({ user_title: 'Mine', folder_id: 7, proxy_mode: 'proxy', proxy_id: 4, interval_override: 5400, enabled: false, fulltext: true, user_agent: 'Reader/1.0' });
  assert.deepEqual(feedForm(f), {
    url: f.url,
    title: 'Mine',
    folder: '7',
    net: 'p4',
    interval: 90,
    enabled: false,
    fulltext: true,
    ua: 'Reader/1.0',
    filter: { enabled: false, rules: [] },
  });
});

test('saving sends seconds and null for what is empty, names the address only when it changed, and nothing the user left alone', () => {
  const was = stored();
  assert.deepEqual(feedPatch(trimmed(feedForm(was)), was), {});
  const sent = trimmed({ ...feedForm(was), url: '  https://example.test/new.xml ', title: ' Mine ', folder: '7', net: 'p4', interval: 90, ua: ' Reader/1.0 ' });
  assert.deepEqual(feedPatch(sent, was), {
    title: 'Mine',
    folder_id: 7,
    proxy_mode: 'proxy',
    proxy_id: 4,
    interval: 5400,
    user_agent: 'Reader/1.0',
    url: 'https://example.test/new.xml',
  });
});

test('saving a title, folder, interval or full text never names the network, the address or the User-Agent', () => {
  const was = stored({ proxy_mode: 'proxy', proxy_id: 4, user_agent: 'Reader/1.0', user_title: 'Old', folder_id: 2, interval_override: 600 });
  const body = feedPatch(trimmed({ ...feedForm(was), title: 'New', folder: '', interval: 30, fulltext: true }), was);
  assert.deepEqual(body, { title: 'New', folder_id: null, interval: 1800, fulltext: true });
  // clearing what was set sends null, never the old value
  assert.deepEqual(feedPatch(trimmed({ ...feedForm(was), title: '  ', ua: '', interval: null }), was), { title: null, user_agent: null, interval: null });
  // pausing alone
  assert.deepEqual(feedPatch(trimmed({ ...feedForm(was), enabled: false }), was), { enabled: false });
  // a route back to "inherit" names both fields
  assert.deepEqual(feedPatch(trimmed({ ...feedForm(was), net: 'inherit' }), was), { proxy_mode: 'inherit', proxy_id: null });
});

test('the fetch a save started is followed as the server says, else as the form says', () => {
  const was = stored();
  const form = trimmed({ ...feedForm(was), title: 'Renamed' });
  assert.equal(followsSave({}, form, was), false);
  assert.equal(followsSave({ refetch_scheduled: true }, form, was), true);
  assert.equal(followsSave({ refetch_scheduled: false }, trimmed({ ...feedForm(was), net: 'direct' }), was), false);
  assert.equal(followsSave({}, trimmed({ ...feedForm(was), net: 'direct' }), was), true);
});

test('a GitHub feed never sends an address, in a save or in a test fetch', () => {
  const was = stored({ kind: 'github', github: repo });
  const sent = trimmed({ ...feedForm(was), url: 'https://elsewhere.test/feed' });
  assert.equal(moved(sent, was), false);
  assert.equal('url' in feedPatch(sent, was), false);
  assert.equal('url' in testBody(sent, was), false);
});

test('a NodeSeek feed keeps its driver URL in a save and a test fetch', () => {
  const was = stored({ url: 'https://www.nodeseek.com/?sortBy=postTime', nodeseek: { mode: 'web', has_cookie: true } });
  const sent = trimmed({ ...feedForm(was), url: 'https://elsewhere.test/feed' });
  assert.equal(moved(sent, was), false);
  assert.equal('url' in feedPatch(sent, was), false);
  assert.equal('url' in testBody(sent, was), false);
});

test('a save the server answers with a fetch is followed: a new address, route or User-Agent, or a resumed feed', () => {
  const was = stored({ enabled: false });
  const form = feedForm(was);
  assert.equal(refetches(form, was), false);
  assert.equal(refetches({ ...form, title: 'Renamed', folder: '7', interval: 30, fulltext: true }, was), false);
  assert.equal(refetches({ ...form, url: 'https://example.test/new.xml' }, was), true);
  assert.equal(refetches({ ...form, net: 'direct' }, was), true);
  assert.equal(refetches({ ...form, ua: 'Reader/1.0' }, was), true);
  assert.equal(refetches({ ...form, enabled: true }, was), true);
  // pausing fetches nothing
  assert.equal(refetches({ ...feedForm(stored()), enabled: false }, stored()), false);
});

test('a test fetch tries the form as it is, not the stored feed', () => {
  const was = stored({ user_agent: 'Old/1.0' });
  assert.deepEqual(testBody({ ...feedForm(was), url: ' https://example.test/try.xml ', net: 'p4', ua: '' }, was), {
    url: 'https://example.test/try.xml',
    proxy_mode: 'proxy',
    proxy_id: 4,
    user_agent: null,
  });
});

test('subscribe again: one request with the address, folder, route, title and every setting, the paused state too', () => {
  const f = stored({ user_title: 'Mine', folder_id: 7, proxy_mode: 'proxy', proxy_id: 4, interval_override: 5400, fulltext: true, user_agent: 'Reader/1.0', enabled: false });
  assert.deepEqual(resubscription(f, true), {
    url: f.url,
    folder_id: 7,
    proxy_mode: 'proxy',
    proxy_id: 4,
    title: 'Mine',
    user_agent: 'Reader/1.0',
    fulltext: true,
    interval: 5400,
    enabled: false,
    filter: { enabled: false, rules: [] },
  });
  // the folder was deleted meanwhile: the feed comes back without one
  assert.equal(resubscription(f, false).folder_id, null);
  // a feed with nothing but defaults sends the defaults
  assert.deepEqual(resubscription(stored(), true), {
    url: stored().url,
    folder_id: null,
    proxy_mode: 'inherit',
    proxy_id: null,
    title: null,
    user_agent: null,
    fulltext: false,
    interval: null,
    enabled: true,
    filter: { enabled: false, rules: [] },
  });
});

test('keyword filter rules are sent only when changed and blank rows are dropped while disabled', () => {
  const was = stored();
  const rule = { target: 'title', match: 'contains' as const, value: '广告' };
  const blank = { target: 'content', match: 'not_contains' as const, value: '  ' };
  const sent = trimmed({ ...feedForm(was), filter: { enabled: true, rules: [rule, blank] } });
  assert.deepEqual(feedPatch(sent, was), { filter: { enabled: true, rules: [rule, { ...blank, value: '' }] } });
  assert.equal(refetches(sent, was), true);
  const off = trimmed({ ...feedForm(was), filter: { enabled: false, rules: [{ ...rule, value: '' }] } });
  assert.deepEqual(feedPatch(off, was), {});
});

test('interval: adaptive is an empty box, never "every 0 minutes"; a fixed one starts from the default', () => {
  assert.equal(feedForm(stored()).interval, null);
  assert.equal(intervalFixed(feedForm(stored())), false);
  assert.equal(intervalFixed(feedForm(stored({ interval_override: 5400 }))), true);
  assert.equal(intervalFor(true, 1800), 30);
  assert.equal(intervalFor(true, undefined), 60);
  // never below the smallest interval the box accepts
  assert.equal(intervalFor(true, 60), 1);
  assert.equal(intervalFor(false, 1800), null);
  // adaptive is sent as no override
  const fixed = stored({ interval_override: 5400 });
  assert.deepEqual(feedPatch({ ...feedForm(fixed), interval: null }, fixed), { interval: null });
  // an emptied box (0) is still a fixed interval waiting for its number, and never "every 0 minutes" on the wire
  assert.equal(intervalFixed({ interval: 0 }), true);
  assert.equal(feedPatch({ ...feedForm(fixed), interval: 0 }, fixed).interval, null);
});

test('a save names only what the user changed: a title edit never resumes a feed that auto-paused meanwhile', () => {
  // the form was opened while the feed ran (`opened`); the server then paused it and a bulk action moved it
  const opened = stored({ folder_id: null });
  const form = { ...feedForm(opened), title: 'Renamed' };
  const patch = feedPatch(trimmed(form), opened);
  assert.deepEqual(patch, { title: 'Renamed' });
  // neither the switch nor the folder is named, so neither is written over what the server has now
  assert.equal('enabled' in patch, false);
  assert.equal('folder_id' in patch, false);
  // flipping the switch is a change, and names it
  assert.deepEqual(feedPatch({ ...form, enabled: false }, opened), { title: 'Renamed', enabled: false });
});

test('dirty-only patch: each field is named alone when it alone changed', () => {
  const was = stored({ user_title: 'Mine', folder_id: 7, proxy_mode: 'proxy', proxy_id: 4, interval_override: 5400, fulltext: false, user_agent: 'Reader/1.0' });
  const form = feedForm(was);
  assert.deepEqual(feedPatch(form, was), {});
  assert.deepEqual(feedPatch({ ...form, title: '  ' }, was), { title: null });
  assert.deepEqual(feedPatch({ ...form, folder: '' }, was), { folder_id: null });
  assert.deepEqual(feedPatch({ ...form, enabled: false }, was), { enabled: false });
  assert.deepEqual(feedPatch({ ...form, fulltext: true }, was), { fulltext: true });
  assert.deepEqual(feedPatch({ ...form, interval: 30 }, was), { interval: 1800 });
  assert.deepEqual(feedPatch({ ...form, ua: '' }, was), { user_agent: null });
  // a route is always named whole: the server takes proxy_id only with proxy_mode
  assert.deepEqual(feedPatch({ ...form, net: 'direct' }, was), { proxy_mode: 'direct', proxy_id: null });
  assert.deepEqual(feedPatch({ ...form, net: 'p9' }, was), { proxy_mode: 'proxy', proxy_id: 9 });
  assert.deepEqual(feedPatch(trimmed({ ...form, url: ' https://example.test/new.xml ' }), was), { url: 'https://example.test/new.xml' });
});

test('health: one word for the state column, the reason for the line under the name', () => {
  assert.deepEqual(health(stored({ last_success_at: 100 })), { is: 'ok' });
  assert.deepEqual(health(stored({ last_success_at: null })), { is: 'pending' });
  assert.deepEqual(health(stored({ error_count: 3, last_error: 'HTTP 503' })), { is: 'failed', times: 3, reason: 'HTTP 503' });
  // stopped by hand: no reason to give
  assert.deepEqual(health(stored({ enabled: false, paused_reason: null })), { is: 'disabled' });
  // the server's fixed sentence becomes a count; anything else is kept as it is
  assert.deepEqual(health(stored({ enabled: false, paused_reason: 'paused after 10 consecutive failures' })), { is: 'paused', after: 10, reason: '' });
  assert.deepEqual(health(stored({ enabled: false, paused_reason: 'gone' })), { is: 'paused', after: null, reason: 'gone' });
  // a paused feed says paused, whatever its last fetch did
  assert.equal(health(stored({ enabled: false, paused_reason: 'gone', error_count: 4 })).is, 'paused');
});

test('health: the status the server says wins over the fields; without one, the fields decide', () => {
  // the fields say failing, the server says it is fine now
  assert.deepEqual(health(stored({ error_count: 3, status: { is: 'ok' } })), { is: 'ok' });
  assert.deepEqual(health(stored({ status: { is: 'pending' } })), { is: 'pending' });
  assert.deepEqual(health(stored({ status: { is: 'disabled' }, enabled: false })), { is: 'disabled' });
  assert.deepEqual(health(stored({ last_error: 'HTTP 503', status: { is: 'failing', errors: 2, retry_at: 9 } })), { is: 'failed', times: 2, reason: 'HTTP 503' });
  assert.deepEqual(health(stored({ enabled: false, status: { is: 'auto_paused', errors: 10, reason: 'paused after 10 consecutive failures' } })), {
    is: 'paused',
    after: 10,
    reason: '',
  });
  assert.deepEqual(health(stored({ enabled: false, status: { is: 'auto_paused', errors: 4, reason: 'gone' } })), { is: 'paused', after: null, reason: 'gone' });
  assert.deepEqual(health(stored({ enabled: false, status: { is: 'auto_paused', errors: 4, reason: '' } })), { is: 'paused', after: 4, reason: '' });
});

test('a problem follows the status the server says when there is one', () => {
  assert.equal(hasProblem({ enabled: true, error_count: 3, status: { is: 'ok' } }), false);
  assert.equal(hasProblem({ enabled: true, error_count: 0, status: { is: 'failing', errors: 1, retry_at: 0 } }), true);
  assert.equal(hasProblem({ enabled: false, error_count: 0, status: { is: 'disabled' } }), true);
  assert.equal(hasProblem({ enabled: true, error_count: 0, status: { is: 'pending' } }), false);
});
