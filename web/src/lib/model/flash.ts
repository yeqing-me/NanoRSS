// A short result said in place, then gone. Pure: no runes, no DOM.

/** The timer functions the flasher uses (the page's own, or a clock a test turns by hand). */
export interface Timers<T = unknown> {
  after: (fn: () => void, ms: number) => T;
  cancel: (timer: T) => void;
}

// Call the timer functions as plain globals: storing `setTimeout` itself on an object and calling it as
// `timers.after(...)` gives it the object as `this`, which browsers reject with "Illegal invocation".
const REAL: Timers = {
  after: (fn, ms) => setTimeout(fn, ms),
  cancel: (t) => clearTimeout(t as number),
};

/**
 * Texts by key, written into `texts` (a `$state` record in the app). A newer message in the same place gets its
 * own time: the older timer is cancelled, so the same words said twice within the time are one message that lasts
 * from the second saying, never one the first timer cuts short. No timer of a cleared session is left behind.
 */
export function flasher<T>(texts: Record<string, string>, timers: Timers<T> = REAL as Timers<T>) {
  const live = new Map<string, T>();
  const stop = (key: string): void => {
    if (live.has(key)) timers.cancel(live.get(key) as T);
    live.delete(key);
  };
  return {
    say(key: string, text: string, ms: number): void {
      stop(key);
      texts[key] = text;
      live.set(
        key,
        timers.after(() => {
          live.delete(key);
          delete texts[key];
        }, ms),
      );
    },
    /** Everything said is gone, and so is every timer (signed out). */
    clear(): void {
      for (const key of [...live.keys()]) stop(key);
      for (const key of Object.keys(texts)) delete texts[key];
    },
  };
}
