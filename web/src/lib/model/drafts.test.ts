import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createDrafts, known } from './drafts.ts';
import { NEW_PAGE, withoutFeeds, withoutFolder } from './public.ts';
import { settingsForm, withoutProxy } from './settings.ts';

type Forms = { general: { page_size: number }; public: { title: string } };

test('a section that is left with unsaved changes finds them when it is opened again', () => {
  const drafts = createDrafts<Forms>();
  assert.equal(drafts.any(), false);
  const form = { page_size: 20 };
  drafts.keep('general', form);
  // what was typed last is what comes back
  assert.deepEqual(drafts.get('general'), form);
  assert.equal('public' in drafts.kept, false);
  assert.equal(drafts.any(), true);
});

test('saving or discarding leaves nothing waiting, and the other sections keep theirs', () => {
  const drafts = createDrafts<Forms>();
  drafts.keep('general', { page_size: 20 });
  drafts.keep('public', { title: 'Reading list' });
  drafts.keep('general', null);
  assert.equal('general' in drafts.kept, false);
  assert.deepEqual(drafts.kept.public, { title: 'Reading list' });
  assert.equal(drafts.any(), true);
  drafts.keep('public', null);
  assert.equal(drafts.any(), false);
  // reporting "nothing unsaved" twice is not an error
  drafts.keep('public', null);
  assert.equal(drafts.any(), false);
});

test('signing out leaves nothing for whoever signs in next', () => {
  const drafts = createDrafts<Forms>();
  drafts.keep('general', { page_size: 20 });
  drafts.keep('public', { title: 'Reading list' });
  drafts.clear();
  assert.deepEqual(drafts.kept, {});
  assert.equal(drafts.any(), false);
});

test('a form that waited does not name what was deleted meanwhile', () => {
  // a folder is ticked on the public page, not saved, then deleted on the folders page: saving the form as it
  // was would be refused by the server, and the page has no row left to untick
  const folders = [{ id: 1 }, { id: 3 }];
  assert.deepEqual(known([3, 2, 1], folders), [3, 1]);
  assert.deepEqual(known([2], folders), []);
  assert.deepEqual(known([], folders), []);
  assert.deepEqual(known([1], []), []);
});

test('a form that waits is a copy: typing on screen, or in the form handed back, changes nothing that waits', () => {
  const drafts = createDrafts<Forms>();
  const form = { page_size: 20 };
  drafts.keep('general', form);
  form.page_size = 99;
  assert.deepEqual(drafts.kept.general, { page_size: 20 });
  const back = drafts.get('general');
  assert.ok(back);
  back.page_size = 50;
  assert.deepEqual(drafts.get('general'), { page_size: 20 });
  assert.equal(drafts.get('public'), undefined);
});

test('a deleted folder, proxy or feed is forgotten by the forms that waited, so a reused id never comes back ticked', () => {
  const drafts = createDrafts<{ public: typeof NEW_PAGE; general: ReturnType<typeof settingsForm> }>();
  drafts.keep('public', { ...NEW_PAGE, folder_ids: [3, 5], feed_ids: [1, 2, 7] });
  drafts.revise('public', (f) => withoutFolder(f, 5));
  drafts.revise('public', (f) => withoutFeeds(f, [2, 7]));
  assert.deepEqual(drafts.get('public')?.folder_ids, [3]);
  assert.deepEqual(drafts.get('public')?.feed_ids, [1]);

  const saved = settingsForm({
    default_interval: 3600,
    default_proxy_id: 1,
    retain_read_days: 30,
    retain_unread_days: 90,
    tombstone_days: 180,
    keyboard_shortcuts: true,
    mark_read_on_open: true,
    page_size: 50,
    fetch_favicons: true,
    user_agent: null,
    referrer_whitelist: [],
    default_user_agent: 'NanoRSS',
    nodeseek_user_agent: 'Mozilla/5.0 (compatible; NanoRSS)',
  });
  drafts.keep('general', { ...saved, proxy: '4', page_size: 20 });
  // another proxy goes: the waiting choice stays
  drafts.revise('general', (f) => withoutProxy(f, 9, saved.proxy));
  assert.equal(drafts.get('general')?.proxy, '4');
  // the chosen one goes: back to what is saved, the rest of the changes still wait
  drafts.revise('general', (f) => withoutProxy(f, 4, saved.proxy));
  assert.equal(drafts.get('general')?.proxy, '1');
  assert.equal(drafts.get('general')?.page_size, 20);
  // nothing waits: nothing to revise
  drafts.clear();
  drafts.revise('general', (f) => withoutProxy(f, 4, saved.proxy));
  assert.equal(drafts.any(), false);
});
