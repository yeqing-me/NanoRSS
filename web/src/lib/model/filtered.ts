import type { FilteredEntry } from '../api/types';

export interface FilteredShown {
  query: string;
  /** 'all' or a feed id as a string. */
  feed: string;
}

/** Filtered entries matching the search box (title or URL) and the subscription picker. */
export function filteredShown(items: readonly FilteredEntry[], by: FilteredShown): FilteredEntry[] {
  const q = by.query.trim().toLowerCase();
  return items.filter(
    (item) =>
      (by.feed === 'all' || String(item.feed_id) === by.feed) &&
      (!q || item.title.toLowerCase().includes(q) || (item.url ?? '').toLowerCase().includes(q)),
  );
}
