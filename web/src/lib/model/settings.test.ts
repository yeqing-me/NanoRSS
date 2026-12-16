import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { Settings } from '../api/types';
import { settingsForm, settingsPatch } from './settings.ts';

const stored: Settings = {
  default_interval: 3600,
  default_proxy_id: 4,
  retain_read_days: 30,
  retain_unread_days: 180,
  tombstone_days: 30,
  keyboard_shortcuts: true,
  mark_read_on_open: true,
  page_size: 50,
  fetch_favicons: true,
  user_agent: null,
  referrer_whitelist: ['img.example.com'],
  default_user_agent: 'NanoRSS/0.1',
  nodeseek_user_agent: 'Mozilla/5.0 (compatible; NanoRSS/0.1)',
};

test('the form shows minutes, the proxy as a choice and an unset User-Agent as empty', () => {
  const f = settingsForm(stored);
  assert.equal(f.default_interval, 60);
  assert.equal(f.proxy, '4');
  assert.equal(f.user_agent, '');
  assert.equal(settingsForm({ ...stored, default_proxy_id: null }).proxy, '');
  assert.equal('default_user_agent' in f, false);
  assert.equal('nodeseek_user_agent' in f, false);
  assert.equal('referrer_whitelist' in f, false);
});

test('discarding a change: the form of what the server has is the same every time it is made', () => {
  // "Discard" on the General page used to convert the form a second time: 60 minutes became 1, and the page
  // stayed unsaved. The form is always made from the stored settings, never from a form.
  const shown = settingsForm(stored);
  const edited = { ...shown, page_size: 20 };
  assert.notDeepEqual(edited, shown);
  assert.deepEqual(settingsForm(stored), shown);
  // @ts-expect-error a form is not Settings: converting it again must not compile
  settingsForm(shown);
});

test('saving sends seconds, the proxy id and null for an empty User-Agent; never the default User-Agent', () => {
  const sent = settingsPatch({ ...settingsForm(stored), default_interval: 15, proxy: '', user_agent: '  Reader/1.0 ' });
  assert.equal(sent.default_interval, 900);
  assert.equal(sent.default_proxy_id, null);
  assert.equal(sent.user_agent, 'Reader/1.0');
  assert.equal('default_user_agent' in sent, false);
  assert.equal('referrer_whitelist' in sent, false);
  assert.equal('proxy' in sent, false);
  // unchanged settings go back as they came
  const { default_user_agent: _, nodeseek_user_agent: ___, referrer_whitelist: __, ...same } = stored;
  assert.deepEqual(settingsPatch(settingsForm(stored)), same);
});
