import assert from 'node:assert/strict';
import { test } from 'node:test';
import { DRIVERS, githubRepo } from './drivers.ts';

test('the add dialog lists RSS/Atom, GitHub and NodeSeek drivers in order', () => {
  assert.deepEqual(
    DRIVERS.map(([id, label]) => [id, label]),
    [
      ['feed', 'RSS/Atom'],
      ['github', 'GitHub'],
      ['nodeseek', 'NodeSeek'],
    ],
  );
});

test('GitHub repository input accepts owner/repo and github.com URLs only', () => {
  assert.equal(githubRepo('owner/repo'), 'owner/repo');
  assert.equal(githubRepo(' owner/repo '), 'owner/repo');
  assert.equal(githubRepo('https://github.com/owner/repo'), 'owner/repo');
  assert.equal(githubRepo('https://github.com/owner/repo.git/'), 'owner/repo');
  assert.equal(githubRepo('https://gitlab.com/owner/repo'), null);
  assert.equal(githubRepo('https://example.test/feed.xml'), null);
  assert.equal(githubRepo('not a repo'), null);
  assert.equal(githubRepo('owner/repo/extra'), null);
  assert.equal(githubRepo(''), null);
});
