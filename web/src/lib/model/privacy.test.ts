import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { Settings } from '../api/types';
import { privacyForm, privacyHosts, sameHosts } from './privacy.ts';

const stored: Settings = {
  default_interval: 3600,
  default_proxy_id: null,
  retain_read_days: 60,
  retain_unread_days: 180,
  tombstone_days: 400,
  keyboard_shortcuts: true,
  mark_read_on_open: true,
  page_size: 50,
  fetch_favicons: true,
  user_agent: null,
  referrer_whitelist: ['img.example.com'],
  default_user_agent: 'NanoRSS/0.1',
  nodeseek_user_agent: 'Mozilla/5.0 (compatible; NanoRSS/0.1)',
};

test('the form is a copy of the saved hosts', () => {
  const f = privacyForm(stored);
  assert.deepEqual(f, ['img.example.com']);
  f.push('cdn.example.com');
  assert.deepEqual(stored.referrer_whitelist, ['img.example.com']);
});

test('hosts sent are trimmed, lower-case, non-empty and unique', () => {
  assert.deepEqual(privacyHosts([' Example.COM ', '', '  ', 'example.com', 'cdn.example.com']), ['example.com', 'cdn.example.com']);
  assert.deepEqual(privacyHosts(['', '  ']), []);
});

test('blank rows, case and order do not count as changes; adding or removing a host does', () => {
  assert.equal(sameHosts(['', ' IMG.Example.com '], stored.referrer_whitelist), true);
  assert.equal(sameHosts(['img.example.com', 'cdn.example.com'], stored.referrer_whitelist), false);
  assert.equal(sameHosts(['img.example.com', 'cdn.example.com'], ['cdn.example.com', 'img.example.com']), true);
  assert.equal(sameHosts([], stored.referrer_whitelist), false);
  assert.equal(sameHosts([], []), true);
});
