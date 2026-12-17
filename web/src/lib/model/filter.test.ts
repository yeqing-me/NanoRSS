import assert from 'node:assert/strict';
import { test } from 'node:test';
import { cleanFilter, sameFilter, validFilterExpr } from './filter.ts';

test('keyword expressions accept and/or, parentheses, quotes and mixed case', () => {
  for (const expr of [
    '广告',
    '广告 and vps',
    '广告 or 推广',
    '(VPS OR 服务器) and 广告',
    "'and' and 'or'",
    '广告 and 推广 and aff',
    '"hello world" or 服务器',
    "'it\\'s' and ok",
  ]) {
    assert.equal(validFilterExpr(expr), true, expr);
  }
});

test('comma-separated terms are OR alternatives and plain phrases keep spaces', () => {
  for (const expr of [
    '广告,vps',
    '广告, vps',
    '出 BageVM,收 115网盘',
    'Apple ID',
    '广告 and vps, 推广',
    '(VPS OR 服务器) and 广告, 推广',
    "'广告, vps', 推广",
  ]) {
    assert.equal(validFilterExpr(expr), true, expr);
  }
});

test('malformed keyword expressions and comma segments are rejected', () => {
  for (const expr of [
    '',
    '   ',
    '广告 and',
    'and 广告',
    '(广告',
    '广告)',
    '()',
    "'unterminated",
    '""',
    "''",
    '广告,',
    ',广告',
    '广告,,vps',
    '广告, vps and',
    "广告, 'unterminated",
  ]) {
    assert.equal(validFilterExpr(expr), false, expr);
  }
});

test('blank rules are errors while enabled and dropped while disabled', () => {
  const rule = { target: 'title', match: 'contains' as const, value: '广告' };
  const blank = { target: 'content', match: 'contains' as const, value: '  ' };
  assert.equal(validFilterExpr(blank.value), false);
  assert.deepEqual(cleanFilter({ enabled: false, rules: [rule, blank] }), { enabled: false, rules: [rule] });
  assert.deepEqual(cleanFilter({ enabled: true, rules: [{ ...rule, value: ' 广告 ' }] }), {
    enabled: true,
    rules: [{ ...rule, value: '广告' }],
  });
});

test('sameFilter ignores surrounding whitespace and rule order stays significant', () => {
  const a = { enabled: true, rules: [{ target: 'title', match: 'contains' as const, value: '广告' }] };
  assert.equal(sameFilter(a, { enabled: true, rules: [{ target: 'title', match: 'contains', value: ' 广告 ' }] }), true);
  assert.equal(sameFilter(a, { enabled: false, rules: a.rules }), false);
  assert.equal(sameFilter(a, { enabled: true, rules: [{ ...a.rules[0]!, target: 'content' }] }), false);
});
