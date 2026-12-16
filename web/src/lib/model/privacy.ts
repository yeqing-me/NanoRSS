// The Privacy page's form: the Referer whitelist as a list of host names.

import type { Settings } from '../api/types';

/** The saved whitelist as the form's values. */
export function privacyForm(s: Settings): string[] {
  return [...s.referrer_whitelist];
}

/** Hosts sent in PATCH: trimmed, lower-case, blank rows dropped, duplicates removed (first position kept). */
export function privacyHosts(values: readonly string[]): string[] {
  const out: string[] = [];
  for (const raw of values) {
    const host = raw.trim().toLowerCase();
    if (host && !out.includes(host)) out.push(host);
  }
  return out;
}

/** Whether the rows differ from the saved list: blank rows, case and order do not count. */
export function sameHosts(values: readonly string[], saved: readonly string[]): boolean {
  const a = privacyHosts(values).sort();
  const b = privacyHosts(saved).sort();
  return a.length === b.length && a.every((host, i) => host === b[i]);
}
