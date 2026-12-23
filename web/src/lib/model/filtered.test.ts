import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { FilteredEntry } from '../api/types';
import { filteredShown } from './filtered.ts';

const row = (id: number, over: Partial<FilteredEntry> = {}): FilteredEntry => ({
  id,
  feed_id: 1,
  feed_title: 'Feed 1',
  title: `Article ${id}`,
  url: `https://example.test/${id}`,
  filtered_at: id,
  matched_rule: null,
  ...over,
});

test('filtered entries filter by title or URL, case-insensitively, and by feed', () => {
  const items = [
    row(1, { title: 'Rust Weekly', url: 'https://rust.example.test/one' }),
    row(2, { feed_id: 2, feed_title: 'Other', title: 'Go Notes', url: 'https://go.example.test/two' }),
    row(3, { title: 'No URL', url: null }),
  ];
  assert.deepEqual(filteredShown(items, { query: '  RUST ', feed: 'all' }).map((x) => x.id), [1]);
  assert.deepEqual(filteredShown(items, { query: 'go.example', feed: 'all' }).map((x) => x.id), [2]);
  assert.deepEqual(filteredShown(items, { query: '', feed: '2' }).map((x) => x.id), [2]);
  assert.deepEqual(filteredShown(items, { query: 'go', feed: '1' }).map((x) => x.id), []);
  assert.deepEqual(filteredShown(items, { query: '', feed: 'all' }).map((x) => x.id), [1, 2, 3]);
});
