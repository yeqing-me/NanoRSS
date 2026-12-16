// The General page's form, and its way to and from what the server stores.

import type { Settings } from '../api/types';

/**
 * Minutes instead of seconds, the default proxy as the dropdown's value ('' is a direct connection), '' for a
 * User-Agent that is not set. It has no `default_proxy_id` on purpose: a form is not `Settings`, so it cannot be
 * turned into a form a second time (that divided the interval by 60 again when a change was discarded).
 */
export type SettingsForm = Omit<Settings, 'default_proxy_id' | 'default_user_agent' | 'nodeseek_user_agent' | 'user_agent' | 'referrer_whitelist'> & {
  proxy: string;
  user_agent: string;
};

export function settingsForm(s: Settings): SettingsForm {
  // `default_user_agent` and `nodeseek_user_agent` are the server's to say: shown, never sent; the whitelist belongs to the Privacy page
  const { default_proxy_id, default_user_agent: _, nodeseek_user_agent: ___, referrer_whitelist: __, ...rest } = s;
  return { ...rest, default_interval: s.default_interval / 60, proxy: default_proxy_id ? String(default_proxy_id) : '', user_agent: s.user_agent ?? '' };
}

/** The body of `PATCH /settings`. */
export function settingsPatch(f: SettingsForm): Omit<Settings, 'default_user_agent' | 'nodeseek_user_agent' | 'referrer_whitelist'> {
  const { proxy, ...rest } = f;
  return {
    ...rest,
    default_interval: Number(f.default_interval) * 60,
    default_proxy_id: proxy ? Number(proxy) : null,
    user_agent: f.user_agent.trim() || null,
  };
}

/** The form without a default proxy that was deleted: the choice goes back to what is saved (`saved`). */
export const withoutProxy = (f: SettingsForm, id: number, saved: string): SettingsForm => (f.proxy === String(id) ? { ...f, proxy: saved } : f);
