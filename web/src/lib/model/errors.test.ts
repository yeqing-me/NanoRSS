import assert from 'node:assert/strict';
import { test } from 'node:test';
import { words, type ApiLike } from './errors.ts';

const tr = (msgid: string, vars?: Record<string, unknown>): string => msgid.replace(/\{(\w+)\}/g, (_, k: string) => String(vars?.[k] ?? ''));
const api = (code: string, message: string, status = 400): ApiLike => ({ status, code, message, retryAfter: null });
const say = (a: ApiLike, zh = true) => words(new Error(a.message), a, tr, zh);

test('an internal error is said in Chinese, the server words kept as a detail', () => {
  assert.deepEqual(say(api('internal', 'internal error', 500)), { text: '服务器内部出错，请稍后再试', detail: 'internal error' });
});

test('an unknown code with an English message leads in Chinese, its own words only in brackets after it', () => {
  assert.deepEqual(say(api('out_of_range', 'interval must be between 60 and 86400 seconds')), {
    text: '请求没有成功（interval must be between 60 and 86400 seconds）',
    detail: null,
  });
});

test('an unknown code whose message is already Chinese is shown as it is', () => {
  assert.deepEqual(say(api('something', '出错了')), { text: '出错了', detail: null });
});

test('in the English interface an unknown English message is the message', () => {
  assert.deepEqual(say(api('invalid_title', 'title too long'), false), { text: 'title too long', detail: null });
});

test('an error page without JSON names the HTTP status', () => {
  assert.deepEqual(say(api('http_error', 'Bad Gateway', 502)), { text: '请求没有成功（HTTP 502）', detail: 'Bad Gateway' });
  assert.equal(say(api('http_error', 'Teapot', 418)).text, '请求没有成功（HTTP 418）');
});

test('known codes have their own words and no detail', () => {
  assert.deepEqual(say(api('wrong_password', 'wrong password')), { text: '当前密码不正确', detail: null });
  assert.deepEqual(say(api('network', 'network', 0)), { text: '网络连接失败，请检查网络后重试', detail: null });
});

test('an error that is not from the API keeps its own message', () => {
  assert.deepEqual(words(new Error('boom'), null, tr), { text: 'boom', detail: null });
  assert.deepEqual(words('plain', null, tr), { text: 'plain', detail: null });
});

test('an expired session is said in our words, not as a request that failed', () => {
  assert.deepEqual(say(api('unauthenticated', 'not signed in', 401)), { text: '登录已过期，请重新登录', detail: null });
});
