// Ship shorter class names. The sources keep the readable names (`table__row--feed`, `is-open`); the build writes
// short ones, like `compactTokens` in vite.config.ts does for the custom properties. No Vite in here, so `node --test`
// runs it (src/styles/classes.test.ts).
//
// A compound name (it contains `-` or `__`) is renamed. A plain word is renamed only when every place it appears in
// is a class (a selector of the stylesheet, a `class=""` or `cls=""` value, `class:word`): `input`, `dialog` or
// `table` are also an event, a type, an element. A name is left alone when
//   - the browser tests (e2e/tests) name it: KEEP, which the test checks against the specs;
//   - a view completes it at run time (`notice--{kind}`, `'btn--' + x`): the name is not in the source as a whole.

import { readdirSync, readFileSync } from 'node:fs';

/** Classes the browser tests in e2e/ name. Not renamed, so the specs keep selecting what they select. */
export const KEEP: readonly string[] = [
  'artbar',
  'artbar__acts',
  'article__meta',
  'article__title',
  'btn--primary',
  'choice--only',
  'dialog__foot',
  'entry__link',
  'formactions',
  'group__actions',
  'is-dirty',
  'is-read',
  'is-selected',
  'listbar',
  'members',
  'mobile-actions',
  'navitem',
  'navitem__mark',
  'pagehead',
  'pagehead__actions',
  'pane--article',
  'pane--list',
  'pane__scroll',
  'prose',
  'savebar',
  'swap',
  'table__edit',
  'table__feed',
  'table__name',
  'table__row',
  'table__rule',
  'table__side',
];

const escape = (name: string): string => name.replace(/[-\\^$*+?.()|[\]{}]/g, '\\$&');
/** Class names as whole words: not part of a longer name, a custom property (`--x`) or an identifier. */
export const words = (names: Iterable<string>, flags = 'g'): RegExp =>
  new RegExp(`(?<![\\w-])(?:${[...names].map(escape).join('|')})(?![\\w-])`, flags);

/** Comments name classes without using them. */
const withoutComments = (text: string): string => text.replace(/<!--[^]*?-->|\/[*][^]*?[*]\/|^[ \t]*\/\/.*$/gm, '');

/** Every class a stylesheet names. */
export const classesOf = (css: string): Set<string> => new Set([...css.matchAll(/\.([a-z][\w-]*)/g)].map((m) => m[1]!));

const count = (text: string, word: string): number => text.match(words([word]))?.length ?? 0;

const classValues = (sources: readonly string[]): string[] =>
  sources.flatMap((s) => [...s.matchAll(/(?:class|cls)="([^"]*)"/g)].map((m) => m[1]!));

/** How many times `word` stands for a class: a `.word` selector in the stylesheet, a class attribute value, `class:word`. */
function classUses(word: string, css: string, sources: readonly string[]): number {
  const selectors = css.match(new RegExp(`[.]${escape(word)}(?![\\w-])`, 'g'))?.length ?? 0;
  const directives = sources.flatMap((s) => [...s.matchAll(/class:([a-z][\w-]*)/g)].map((m) => m[1]!));
  return selectors + classValues(sources).reduce((n, v) => n + count(v, word), 0) + directives.filter((d) => d === word).length;
}

/** The beginnings of a name that a view completes at run time: `notice--` in `class="notice--{kind}"`. */
export const dynamicPrefixes = (sources: readonly string[]): Set<string> =>
  new Set(sources.flatMap((s) => [...s.matchAll(/([a-z][\w-]*(?:__|-))(?=\{|\$\{|['"`])/g)].map((m) => m[1]!)));

/** `a`, `b`, … `z`, `A`, … `Z`, `aa`, `ab`, … */
function* shortNames(): Generator<string> {
  const letters = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ';
  for (let n = 1; ; n++) {
    for (let i = 0; i < letters.length ** n; i++) {
      let s = '';
      for (let k = i, j = 0; j < n; j++, k = Math.floor(k / letters.length)) s = letters[k % letters.length] + s;
      yield s;
    }
  }
}

/**
 * The new name of each class that is renamed: the ones used most (and longest) get the shortest names. A new name
 * never equals a class that is styled or written in a view. `files` are what uses the names besides the stylesheet:
 * the views, the scripts, index.html.
 */
export function planClasses(styles: string, files: readonly string[], keep: readonly string[] = KEEP): Map<string, string> {
  const css = withoutComments(styles);
  const sources = files.map(withoutComments);
  const existing = classesOf(css);
  const taken = new Set([...existing, ...classValues(sources).flatMap((v) => v.split(/\s+/))]);
  const prefixes = [...dynamicPrefixes([css, ...sources])];
  const text = [css, ...sources].join('\n');
  const compound = (c: string): boolean => c.includes('-') || c.includes('__');
  const names = [...existing]
    .filter((c) => !keep.includes(c) && !prefixes.some((p) => c.startsWith(p)))
    .filter((c) => compound(c) || classUses(c, css, sources) === count(text, c))
    .map((c) => ({ c, weight: count(text, c) * c.length }))
    .sort((a, b) => b.weight - a.weight || (a.c < b.c ? -1 : 1));
  const free = shortNames();
  const plan = new Map<string, string>();
  for (const { c } of names) {
    let short = free.next().value as string;
    while (taken.has(short)) short = free.next().value as string;
    plan.set(c, short);
  }
  return plan;
}

/** `text` with every renamed class written by its new name. */
export function renameClasses(text: string, plan: ReadonlyMap<string, string>): string {
  if (!plan.size) return text;
  const any = words([...plan.keys()].sort((a, b) => b.length - a.length));
  return text.replace(any, (c) => plan.get(c) ?? c);
}

const filesIn = (dir: URL): URL[] =>
  readdirSync(dir, { withFileTypes: true }).flatMap((e) => (e.isDirectory() ? filesIn(new URL(`${e.name}/`, dir)) : [new URL(e.name, dir)]));

/**
 * What the build renames in the web project at `root`: the stylesheet, every view and script (the tests are not part
 * of the build), index.html. `rewritten` are their URLs, spelled the way a path is on any system.
 */
export function projectClasses(root: URL): { plan: Map<string, string>; rewritten: Set<string> } {
  const css = new URL('src/styles/app.css', root);
  const page = new URL('index.html', root);
  const views = filesIn(new URL('src/', root)).filter((f) => /[.](svelte|ts)$/.test(f.pathname) && !f.pathname.endsWith('.test.ts'));
  const plan = planClasses(readFileSync(css, 'utf8'), [page, ...views].map((f) => readFileSync(f, 'utf8')));
  return { plan, rewritten: new Set([css, ...views].map((f) => f.href)) };
}
