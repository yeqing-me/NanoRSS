// API errors in the interface language. Pure (see ./purity.test.ts): the translator is passed in.
//
// The server's messages are fixed English strings. Known codes get our own wording. Anything else is never shown
// bare: a sentence in the interface language leads, and the server's own words follow as a secondary detail.

type Vars = Record<string, string | number | null | undefined>;
export type Tr = (msgid: string, vars?: Vars) => string;

/** What `ApiError` (lib/api/client.ts) carries; kept structural so this file needs no import from outside. */
export interface ApiLike {
  status: number;
  code: string;
  message: string;
  retryAfter: number | null;
}

export interface Words {
  /** The sentence to show. */
  text: string;
  /** The server's own words, when `text` does not already contain them: for a smaller, secondary line. */
  detail: string | null;
}

/** Text written in Chinese (or another CJK script) is shown as it is; English from the server is not. */
const CJK = /[　-〿㐀-鿿豈-﫿]/;

/** `zh`: the interface is Chinese, so English from the server is not shown as the message itself. */
export function words(e: unknown, api: ApiLike | null, tr: Tr, zh = true): Words {
  if (!api) {
    const m = e instanceof Error ? e.message : String(e);
    return { text: m, detail: null };
  }
  const m = api.message;
  const own = (text: string): Words => ({ text, detail: null });
  // a fixed sentence of ours, with the server's words kept for whoever needs them
  const said = (text: string): Words => ({ text, detail: m && m !== api.code ? m : null });
  switch (api.code) {
    case 'network':
      return own(tr('网络连接失败，请检查网络后重试'));
    case 'too_many_attempts':
      return own(tr('尝试次数过多，请 {n} 秒后再试', { n: api.retryAfter ?? 60 }));
    case 'invalid_credentials':
      return own(tr('用户名或密码不正确'));
    case 'unauthenticated':
      return own(tr('登录已过期，请重新登录'));
    case 'wrong_password':
      return own(tr('当前密码不正确'));
    case 'invalid_setup_token':
      return own(tr('设置令牌不正确'));
    case 'weak_password':
      return /at least/.test(m)
        ? own(tr('至少需要 {n} 个字符', { n: 12 }))
        : /common|simple/.test(m)
          ? own(tr('密码太常见或太简单'))
          : said(tr('密码不符合要求'));
    case 'fetch_failed':
      return own(tr('无法订阅这个地址（{error}）', { error: m }));
    case 'no_feed_found':
      return own(tr('这个地址里没有找到可以订阅的内容'));
    case 'invalid_url':
      return own(tr('网址无效'));
    case 'invalid_cookie':
      return own(tr('Cookie 无效'));
    case 'invalid_mode':
      return own(tr('抓取方式无效'));
    case 'invalid_filter':
      return own(tr('过滤规则无效'));
    case 'invalid_repo':
      return own(tr('请输入 owner/repo 或 GitHub 仓库地址'));
    case 'private_repo':
      return own(tr('不支持非公开仓库'));
    case 'duplicate':
      return own(/folder/.test(m) ? tr('已有同名文件夹') : /proxy/.test(m) ? tr('已有同名代理') : tr('已经订阅过这个地址'));
    case 'slug_taken':
      return own(tr('这个地址已被占用'));
    case 'invalid_token':
      return own(tr('GitHub 拒绝了这个 Token'));
    case 'github_unreachable':
      return said(tr('无法连接到 GitHub，请稍后再试'));
    case 'too_soon':
      return own(tr('刚刚已执行过，请稍后再试'));
    case 'busy':
      return own(tr('这个订阅正在抓取'));
    case 'invalid_opml':
      return said(tr('不是有效的 OPML 文件'));
    case 'no_fulltext': {
      const http = /HTTP (\d{3}[^)]*)$/.exec(m);
      return http
        ? own(tr('原网页返回 HTTP {status}', { status: http[1] }))
        : /no article/.test(m)
          ? own(tr('原网页里没有找到正文'))
          : said(tr('无法提取正文'));
    }
    case 'internal':
      return said(tr('服务器内部出错，请稍后再试'));
    case 'not_found':
      return said(tr('找不到这项内容，它可能已被删除'));
    case 'bad_csrf_token':
    case 'bad_origin':
      return said(tr('页面已过期，请刷新后再试'));
    case 'http_error':
      // no JSON body: a proxy in front of NanoRSS, or the server is not running
      return said(tr('请求没有成功（HTTP {status}）', { status: String(api.status) }));
    default:
      // a code we have no words for (a validation message, say): our sentence first, its own words in brackets after it
      return !zh || CJK.test(m) ? own(m) : own(tr('请求没有成功（{reason}）', { reason: m }));
  }
}
