// The keyword filter form: target choices per driver, expression validation and blacklist rule helpers.

import type { FilterConfig, FilterRule } from '../api/types';

export const MAX_FILTER_RULES = 50;
export const MAX_FILTER_EXPR = 1024;

type Token =
  | { kind: 'lparen' }
  | { kind: 'rparen' }
  | { kind: 'and' }
  | { kind: 'or' }
  | { kind: 'word'; value: string };

function lex(input: string): Token[] | null {
  const chars = [...input];
  const out: Token[] = [];
  let i = 0;
  while (i < chars.length) {
    const c = chars[i]!;
    if (/\s/.test(c)) {
      i++;
      continue;
    }
    if (c === '(' || c === ')') {
      out.push({ kind: c === '(' ? 'lparen' : 'rparen' });
      i++;
      continue;
    }
    if (c === "'" || c === '"') {
      const quote = c;
      i++;
      let word = '';
      let closed = false;
      while (i < chars.length) {
        const ch = chars[i++]!;
        if (ch === quote) {
          closed = true;
          break;
        }
        if (ch === '\\') {
          if (i >= chars.length) return null;
          word += chars[i++]!;
        } else {
          word += ch;
        }
      }
      if (!closed || !word.trim()) return null;
      out.push({ kind: 'word', value: word.toLowerCase() });
      continue;
    }
    let word = '';
    while (i < chars.length) {
      const ch = chars[i]!;
      if (/\s/.test(ch) || ch === '(' || ch === ')' || ch === "'" || ch === '"') break;
      word += ch;
      i++;
    }
    if (!word) return null;
    if (word.toLowerCase() === 'and') out.push({ kind: 'and' });
    else if (word.toLowerCase() === 'or') out.push({ kind: 'or' });
    else out.push({ kind: 'word', value: word.toLowerCase() });
  }
  return out;
}

class ExprParser {
  private pos = 0;
  private readonly tokens: Token[];
  constructor(tokens: Token[]) {
    this.tokens = tokens;
  }

  parse(): void {
    if (!this.tokens.length) throw new Error('empty');
    this.parseOr(0);
    if (this.pos !== this.tokens.length) throw new Error('trailing');
  }

  private peek(): Token | undefined {
    return this.tokens[this.pos];
  }

  private next(): Token | undefined {
    return this.tokens[this.pos++];
  }

  private parseOr(depth: number): void {
    if (depth > 64) throw new Error('deep');
    this.parseAnd(depth);
    while (this.peek()?.kind === 'or') {
      this.pos++;
      this.parseAnd(depth);
    }
  }

  private parseAnd(depth: number): void {
    this.parsePrimary(depth);
    while (this.peek()?.kind === 'and') {
      this.pos++;
      this.parsePrimary(depth);
    }
  }

  private parsePrimary(depth: number): void {
    const token = this.next();
    if (!token) throw new Error('missing');
    if (token.kind === 'word') return;
    if (token.kind === 'lparen') {
      this.parseOr(depth + 1);
      if (this.next()?.kind !== 'rparen') throw new Error('rparen');
      return;
    }
    throw new Error('unexpected');
  }
}

function splitTerms(input: string): string[] | null {
  const chars = [...input];
  const parts: string[] = [];
  let quote: string | null = null;
  let start = 0;
  for (let i = 0; i < chars.length; i++) {
    const ch = chars[i]!;
    if (quote) {
      if (ch === '\\') {
        if (i + 1 >= chars.length) return null;
        i++;
      } else if (ch === quote) quote = null;
    } else if (ch === "'" || ch === '"') quote = ch;
    else if (ch === ',') {
      parts.push(chars.slice(start, i).join(''));
      start = i + 1;
    }
  }
  if (quote) return null;
  parts.push(chars.slice(start).join(''));
  return parts;
}

function hasBooleanSyntax(segment: string): boolean {
  for (const ch of segment) if (ch === '(' || ch === ')' || ch === "'" || ch === '"') return true;
  return segment.split(/\s+/).some((word) => word.toLowerCase() === 'and' || word.toLowerCase() === 'or');
}

function validStrictExpr(s: string): boolean {
  const tokens = lex(s);
  if (!tokens) return false;
  try {
    new ExprParser(tokens).parse();
    return true;
  } catch {
    return false;
  }
}

/** Whether a rule value has the grammar the server accepts: comma-separated OR terms, with boolean expressions. */
export function validFilterExpr(input: string): boolean {
  const s = input.trim();
  if (!s || [...s].length > MAX_FILTER_EXPR) return false;
  const parts = splitTerms(s);
  if (!parts) return false;
  return parts.every((part) => {
    const segment = part.trim();
    if (!segment) return false;
    return hasBooleanSyntax(segment) ? validStrictExpr(segment) : true;
  });
}

export const cloneFilter = (f: FilterConfig): FilterConfig => ({
  enabled: f.enabled,
  rules: f.rules.map((r) => ({ ...r })),
});

/** Form rules as sent: trimmed values; blank rows are dropped when the filter is off. */
export function cleanFilter(f: FilterConfig): FilterConfig {
  const enabled = !!f.enabled;
  const rules = f.rules
    .map((r): FilterRule => ({ target: r.target, match: r.match, value: r.value.trim() }))
    .filter((r) => enabled || r.value !== '');
  return { enabled, rules };
}

export function sameFilter(a: FilterConfig, b: FilterConfig): boolean {
  if (a.enabled !== b.enabled || a.rules.length !== b.rules.length) return false;
  return a.rules.every(
    (r, i) => r.target === b.rules[i]!.target && r.match === b.rules[i]!.match && r.value.trim() === b.rules[i]!.value.trim(),
  );
}

