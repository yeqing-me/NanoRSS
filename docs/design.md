# NanoRSS 设计文档

> 状态：现行设计文档（随实现维护，当前对应 v0.2.x；初稿 2026-11-30）
> 背景与调研：`docs/research/00-synthesis.md`（决策记录见其 §11）及 03（安全）、06（原生客户端）两份专题报告；其余调研原文见 git 历史。
> 本文是实现的唯一依据；与调研报告冲突时以本文为准。行为或决策变化时在同一个 PR 里更新本文。

---

## 1. 目标与边界

**一句话**：单容器、单二进制、只依赖 SQLite、默认安全的个人 RSS 阅读器；代理友好、GitHub 一等公民、可以只公开你想公开的那部分。

### 1.1 目标
- 单用户登录（首启一次性 setup token）。
- 订阅普通 Feed（RSS 0.9x/1.0/2.0、Atom、JSON Feed），一级文件夹。
- 安全抓取：唯一出站入口 `safehttp`，URL 与端口校验，体积/时间上限。
- 自适应调度、条件请求、退避、自动暂停、去重、保留策略。
- 命名代理（HTTP/HTTPS/SOCKS5/SOCKS5h），全局默认 + 每 Feed 选择，fail-closed。
- GitHub 仓库源（releases/commits/tags 子源）+ 单个全局 Token。
- 公开集合（Collection）：多选 Feed/文件夹 → `/p/{slug}` HTML + RSS/Atom/JSON Feed/OPML。
- OPML 导入/导出。
- Svelte 5 SPA：三栏（桌面）/ 单栏（移动）、快捷键、暗色。
- Docker：distroless static-debian13 nonroot、只读根文件系统。
- 网站图标与文章全文抽取（§5.6、§5.7，v0.2 起）。

### 1.2 非目标（当前不做）
多用户、第三方客户端 API（GReader，规划中 / 未排期）、全文搜索（规划中 / 未排期）、媒体代理（规划中 / 未排期）、过滤规则（规划中 / 未排期）、WebSub、AI、插件、多级文件夹、PWA 离线、跨平台客户端与设备令牌认证（规划中，未排期，评估见 `docs/research/06-native-client.md`）。

### 1.3 预算（CI 校验）
| 指标 | 上限 |
|---|---|
| 镜像（压缩，单架构） | 12 MB |
| 峰值常驻内存（VmHWM，负载下） | 30 MiB |
| 冷启动到可服务 | 300 ms |
| 前端产物（gzip，全部 JS+CSS） | 92 KiB |
| 规模 | 500 feeds / 50 万条目，时间线翻页 p95 < 50 ms |

所有发布和 CI 构建都用 `release` 配置（`opt-level = "s"`、fat LTO）；只有 `scale` 作业用 `--profile ci`（继承 `release`，thin LTO、并行代码生成）：它的耗时受 SQLite 限制，与链接方式无关。

内存预算原为「空闲 RSS 25 MB」，只在容器刚启动、什么都没做时测量；而生产实例（117 个订阅）实测常驻 76 MiB、峰值 94 MiB，空闲指标管不到真正的开销。现改为**峰值**常驻内存（`/proc/<pid>/status` 的 VmHWM，含二进制映射），由 CI `load` 作业（`e2e/load/memory.ts`）在接近生产的负载下测量：4 个 CPU，120 个订阅分布在 40 个主机、经 SOCKS5h 代理抓取，含网站图标、手动与自动全文（含约 1 MiB 的文章页）、公开页、第二轮更新和登录。同一负载下 0.2.2 的峰值约 76 MiB，以下改动之后约 24 MiB（本机 release 构建交替各跑 12 次：中位数 24.4 MiB，同机 0.2.7 为 30.1 MiB），离预算约 5 MiB。`ci` 构建（thin LTO）的二进制更大，多映射约 1 MiB，所以 PR 也用 release 构建，预算只评判实际发布的二进制。同一二进制、同一负载，单次运行的峰值随分配器状态和机器相差两三 MiB（同一个 `ci` 构建在 CI 上为 28.9–32.5 MiB），所以 CI 连跑五次、按中位数判定。为此做的取舍：

- tokio 用单线程（`current_thread`）运行时，blocking 线程池最多 2 个线程，只读连接 2 个、每个 SQLite 连接页缓存 512 KiB。多线程运行时按 CPU 数起工作线程，mimalloc 的每线程堆让每个线程都停在自己的高水位；单用户服务用不上多核并行。
- blocking 任务（解析、全文抽取、argon2、查询）结束后归还本线程的空闲堆（`crate::blocking`），否则线程空闲 10 s 退出前一直占着最大一次任务的内存。
- SQLite 也经 mimalloc 分配（启动时 `sqlite3_config(SQLITE_CONFIG_MALLOC)`，仅 musl 目标）。留在 musl 的 mallocng 上时，页缓存、记录和语句这类约一页（4 KiB）大小、随每次读事务反复分配释放的块把 musl 的堆打碎：一组块要全部空闲才还给系统，全部订阅更新一轮后会有两三 MiB 已释放的页永久常驻（0.2.6 起读路径变化后，峰值因此从约 28.6 涨到约 30 MiB）。改到 mimalloc 后它们与其余分配共用立即 purge 的 arena，并在线程空闲时被 `collect_thread_heap()` 回收，峰值降约 5 MiB、空闲后常驻降约 6 MiB。
- 解析订阅、全文抽取和 argon2 这类瞬时占用大的任务全局一次只运行一个（`crate::heavy`），峰值不再叠加；查询不受限制。解析时 feed-rs 读完正文即释放原始字节，条目边转换（清洗）边释放解析结果。
- 全文抽取前先剥掉注释、`script`、`style` 和内联 SVG（抽取器本来也丢弃它们，但要先建进 DOM 并复制两三份）；全文网页只读到 4 MiB、找图标时网站首页只读前 256 KiB、图标只读到 128 KiB，不再先读满全局的 `FETCH_MAX_BODY` 再丢弃。
- argon2id 默认参数从 m=19 MiB、t=2 改为 OWASP 等价配置中内存最小的 m=7 MiB、t=5（§8.1）。
- release 按体积优化（`opt-level = "s"`，argon2 / blake2 仍为 3）：映射进内存的代码约占常驻的三分之一，二进制从 12.9 MB 降到约 10 MB、常驻少约 2.5 MiB，负载测试的抓取与解析耗时不变。
- `FETCH_CONCURRENCY` 默认 8 → 4：解析一次只做一个，更多并发只是让下载完的正文排队占内存；负载测试中抓取耗时不变，峰值低约 4 MiB。
- 不保留空闲 HTTP 连接（`pool_max_idle_per_host(0)`）：同一订阅下次抓取在几十分钟之后，连接池里的连接却一直占着读写缓冲（40 个主机时约 3 MiB）。代价是同一主机的连续请求各自握手。NodeSeek 网页抓取批次使用独立的复用客户端（每主机最多 4 条空闲连接，见 §6.4），普通抓取仍不保留空闲连接。
- 二次抓取跳过重复清洗（迁移 `0007` `entries.source_hash`）：按原始输入 + 清洗版本计算哈希，命中已入库哈希的条目直接跳过 `ammonia`；摘要抽取限长 64 KiB；公开页 `summary`/`title` 模式不查 `content_html`；裁剪未用 SQLite 扩展（`.cargo/config.toml` `LIBSQLITE3_FLAGS`，保留 JSON1 与 STAT4）及 `reqwest` `brotli` 解码窗口（回退 gzip）。

前端预算按「全部 JS+CSS 的 gzip 总和」计（CI 统计 `dist/assets`，现为 100 KiB）；它从 60 KiB 起，随界面实现与状态模型收口几次上调（2026-12 清理无用图标/文案后，因全量修复前端竞态并将隐式状态机显式化为纯模型从 92 KiB 调至 100 KiB，实测约 95.4 KiB），每次都是在清掉无用代码之后、只能删功能或修复才能压回去时才调，历次数字与取舍见 git 历史。新增前端代码前先量 `dist/assets` 的 gzip 体积；省体积的做法优先于调预算：Vite 不生成 modulepreload polyfill、组件一律按 runes 模式编译、状态模型不依赖 Svelte。

约定：**组件不展开属性**（不用 `{...rest}`），需要透传的属性写进 props 类型，类型检查会拒绝清单之外的属性；Svelte 的通用展开会带上 `<select>`、自定义元素、样式与类名合并等这里用不到的运行时（四个包装控件逐个列出属性后省了约 2.7 KB）。

---

## 2. 总体架构

```
                    ┌──────────────────────── nanorss 进程 ───────────────────────────┐
 浏览器(SPA) ──────▶ │ axum Router                                                       │
  /api/v1/*         │  ├─ middleware: 安全头/CSP · 请求体上限 · 超时 · 压缩 · 会话 · CSRF  │
  /assets/*, /*     │  ├─ api::v1        管理端 JSON API ───────────┐                   │
 匿名访客 ─────────▶ │  ├─ public (/p/*)  手写 SSR，零 JS，无会话 ───┤                   │
  /p/{slug}         │  └─ static         rust-embed SPA 资源        │                   │
                    │                                               ▼                   │
                    │  service 层（feeds / entries / collections / github / proxies）    │
                    │        │ 读：只读连接池            │ 写：Writer 线程（mpsc 队列）   │
                    │        ▼                           ▼                              │
                    │   SQLite (WAL) /data/nanorss.db                                    │
                    │                                                                   │
                    │  fetch::Scheduler ──▶ worker(Semaphore 全局 + 每主机) ──▶ safehttp  │──▶ Internet
                    │                                    │                 (直连/代理)   │
                    │                                    └─▶ feed::parse → sanitize → store
                    └───────────────────────────────────────────────────────────────────┘
```

**四个“唯一”原则**
1. 唯一出站入口：所有对外 HTTP（Feed、GitHub、代理测试、后续图标/全文）只能经 `safehttp`。
2. 唯一 HTML 管线：所有第三方 HTML 只能经 `feed::sanitize`（ammonia），入库前完成。
3. 唯一密钥服务：所有机密字段只能经 `secret::Keyring` 加解密。
4. 公开面隔离：`public` 模块只能使用 `store::public_*` 投影查询，不得引用管理端 DTO。

---

## 3. 运行与部署

### 3.1 容器
- 运行镜像：`gcr.io/distroless/static-debian13:nonroot`（UID/GID 65532），ENTRYPOINT `/nanorss`，默认子命令 `serve`。
- 数据卷：`/data`（SQLite、WAL、自动生成的 KEK）。**必须是本地文件系统**，禁止 NFS/SMB（WAL 不支持网络文件系统）；计划在启动时检测 `statfs` magic，命中网络 FS 拒绝启动（可用 `NANORSS_ALLOW_NETWORK_FS=1` 强制）——**尚未实现**，见 §13。
- 健康检查：`/nanorss healthcheck`（请求本地 `/healthz`，退出码 0/1）。
- compose 加固：`read_only: true`、`cap_drop: [ALL]`、`no-new-privileges`、`tmpfs /tmp`、`pids_limit`、`mem_limit`、端口仅绑定 `127.0.0.1`（前置反代做 TLS）。

### 3.2 子命令
| 命令 | 作用 |
|---|---|
| `nanorss serve` | 默认，启动服务 |
| `nanorss healthcheck` | 容器健康检查 |
| `nanorss version` | 打印版本 |
| `nanorss reset-password` | **未实现 / 规划中**：交互/从 stdin 重置管理员密码并撤销全部会话 |
| `nanorss rotate-key` | **未实现 / 规划中**：生成新 DEK，重加密机密字段（可先只做 KEK 重包裹） |

当前 `src/cli.rs` 只实现 `serve`、`healthcheck`、`version`、`help`；标「未实现」的两项在落地前没有对应的恢复途径。参数解析手写（子命令 + 环境变量），不引入 clap。

### 3.3 配置（环境变量，`NANORSS_` 前缀）
| 变量 | 默认 | 说明 |
|---|---|---|
| `LISTEN` | `0.0.0.0:8080` | 监听地址 |
| `DATA_DIR` | `/data` | 数据目录 |
| `BASE_URL` | 必填（开发可省略=`http://localhost:8080`） | 外部访问地址；用于 Origin 校验、公开 Feed 绝对链接、cookie 策略 |
| `KEK_FILE` | `/run/secrets/nanorss_kek` | 32 字节 KEK（原始或 base64）。不存在时首启生成 `${DATA_DIR}/kek` 并告警 |
| `TRUSTED_PROXIES` | 空 | 可信反代 CIDR，逗号分隔；仅这些来源的 `X-Forwarded-For/Proto` 被采信 |
| `PASSWORD_HASH` | `standard` | 密码哈希强度：`standard` / `strong`（§8.1） |
| `FETCH_CONCURRENCY` | `4` | 全局并发抓取（0.2.2 及以前为 8；解析一次只做一个，更多并发只是让下载好的正文排队占内存） |
| `FETCH_PER_HOST` | `2` | 单主机并发 |
| `FETCH_TIMEOUT` | `20s` | 单请求总超时 |
| `FETCH_MAX_BODY` | `15MiB` | 解压后最大响应体 |
| `FETCH_ALLOW_PORTS` | 空 | 在 80/443 之外额外允许的目标端口，逗号分隔 |
| `LOG` | `info` | tracing 过滤表达式 |
| `LOG_FORMAT` | `text` | `text` / `json` |
| `ALLOW_NETWORK_FS` | `0` | 见 3.1（**尚未实现**，见 §13） |

运行时可变设置（全局默认代理、保留天数、默认轮询间隔、快捷键开关等）存 `settings` 表，经 UI 修改。

### 3.4 首次启动
1. 无用户时生成 128-bit 一次性 setup token，打印到日志（`WARN` 级，单行）。
2. SPA 检测 `GET /api/v1/auth/state` 返回 `needs_setup` → 显示 setup 页，要求 token + 用户名 + 密码。
3. 成功后 token 失效；之后 setup 接口永久 404。

---

## 4. 数据模型

### 4.1 约定
- SQLite，`PRAGMA journal_mode=WAL; synchronous=NORMAL; foreign_keys=ON; busy_timeout=5000;` 每个连接设置；`temp_store=MEMORY`。
- 所有表 `STRICT`。时间统一 Unix 秒 `INTEGER`（UTC）。
- 写入唯一路径：`store::Writer`（独立 OS 线程持有唯一写连接，经 `mpsc` 接收闭包，事务内执行）；读走 `r2d2` 风格的小型只读连接池（4 连接，`query_only=ON`）。
- 迁移：`PRAGMA user_version` + `migrations/NNNN_*.sql`（`include_str!` 嵌入），启动时单事务依次执行；失败即退出。
- 内部 ID 为整数；对外暴露的公开标识只有 Collection slug。
- 定期维护：每日 `PRAGMA optimize`；保留清理后 `PRAGMA incremental_vacuum`（`auto_vacuum=INCREMENTAL` 于首次建库设置）；`wal_checkpoint(TRUNCATE)` 在空闲时执行。
- 备份：`VACUUM INTO '/data/backup-YYYYMMDD.db'`（管理端 API 触发）。

### 4.2 Schema（见 `migrations/`）

```sql
-- 运行时设置（键值）
CREATE TABLE settings (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL              -- JSON 编码
) STRICT;

-- 单用户
CREATE TABLE users (
  id                  INTEGER PRIMARY KEY CHECK (id = 1),
  username            TEXT    NOT NULL,
  password_hash       TEXT    NOT NULL,   -- argon2id PHC 字符串
  password_changed_at INTEGER NOT NULL,
  created_at          INTEGER NOT NULL
) STRICT;

CREATE TABLE sessions (
  id_hash      BLOB    PRIMARY KEY,       -- SHA-256(会话 token)
  csrf_token   BLOB    NOT NULL,          -- 32 字节随机
  created_at   INTEGER NOT NULL,
  last_seen_at INTEGER NOT NULL,
  expires_at   INTEGER NOT NULL,          -- 绝对过期
  user_agent   TEXT,
  ip           TEXT
) STRICT;

CREATE TABLE login_throttle (
  key          TEXT    PRIMARY KEY,       -- 'ip:<addr>' / 'user'
  failures     INTEGER NOT NULL,
  window_start INTEGER NOT NULL,
  locked_until INTEGER
) STRICT;

-- 被 KEK 包裹的数据密钥
CREATE TABLE keyring (
  id          INTEGER PRIMARY KEY,
  wrapped_dek BLOB    NOT NULL,           -- AES-256-GCM(KEK, DEK)
  nonce       BLOB    NOT NULL,
  active      INTEGER NOT NULL CHECK (active IN (0,1)),
  created_at  INTEGER NOT NULL
) STRICT;

CREATE TABLE folders (
  id         INTEGER PRIMARY KEY,
  name       TEXT    NOT NULL COLLATE NOCASE UNIQUE,
  position   INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE proxies (
  id           INTEGER PRIMARY KEY,
  name         TEXT    NOT NULL COLLATE NOCASE UNIQUE,
  scheme       TEXT    NOT NULL CHECK (scheme IN ('http','https','socks5','socks5h')),
  host         TEXT    NOT NULL,
  port         INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
  username     TEXT,
  password_enc BLOB,                      -- secret::Sealed
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL
) STRICT;

CREATE TABLE feeds (
  id               INTEGER PRIMARY KEY,
  kind             TEXT    NOT NULL CHECK (kind IN ('feed','github')),
  url              TEXT    NOT NULL UNIQUE,   -- 抓取地址（不含凭据）
  site_url         TEXT,
  title            TEXT    NOT NULL,          -- 来自源
  user_title       TEXT,                      -- 用户重命名
  description      TEXT,
  folder_id        INTEGER REFERENCES folders(id) ON DELETE SET NULL,
  proxy_mode       TEXT    NOT NULL DEFAULT 'inherit'
                           CHECK (proxy_mode IN ('inherit','direct','proxy')),
  proxy_id         INTEGER REFERENCES proxies(id) ON DELETE RESTRICT,
  enabled          INTEGER NOT NULL DEFAULT 1,
  -- 调度
  interval_override INTEGER,                  -- 秒；NULL = 自适应
  next_fetch_at    INTEGER NOT NULL,
  last_fetched_at  INTEGER,
  last_success_at  INTEGER,
  etag             TEXT,
  -- body_hash     BLOB（0002 迁移）：上次入库响应的 SHA-256，见 §5.3
  last_modified    TEXT,
  redirect_to      TEXT,                      -- 永久重定向目标（待确认）
  redirect_count   INTEGER NOT NULL DEFAULT 0,-- 连续指向 redirect_to 的次数
  ttl_floor        INTEGER,                   -- 来自 RSS ttl / Cache-Control，秒
  skip_hours       INTEGER NOT NULL DEFAULT 0,-- 保留列（历史预留，运行时不再读取）
  skip_days        INTEGER NOT NULL DEFAULT 0,-- 保留列（历史预留，运行时不再读取）
  error_count      INTEGER NOT NULL DEFAULT 0,
  last_error       TEXT,                      -- 已脱敏
  paused_reason    TEXT,                      -- 自动暂停原因
  -- user_agent    TEXT（0006 迁移）：该订阅自己的 User-Agent；NULL = 跟随全局，见 §5.4
  -- config_rev    INTEGER NOT NULL DEFAULT 0（0009 迁移）：修改 URL/路由/UA/启停时递增，防在途抓取覆盖并发编辑
  -- public_salt   TEXT（0009 迁移）：改址/重定向/仓库改名时锁定原 URL，保公开页永久链接与 RSS guid 稳定
  -- nodeseek_mode TEXT（0010 迁移）：NodeSeek 订阅的来源 `rss` / `web`；NULL = 普通订阅，见 §6.4
  -- cookie_enc    BLOB（0010 迁移）：NodeSeek 网页抓取的加密 Cookie（`secret::Sealed`）；NULL = 未设置
  -- nodeseek_cursor INTEGER（0011 迁移）：NodeSeek 网页抓取的最小可抓取帖子 ID；更小的首页旧帖不回填，见 §6.4
  -- filter_enabled  INTEGER NOT NULL DEFAULT 0（0012 迁移）：是否启用订阅关键词黑名单，见 §4.4
  -- filter_rules    TEXT NOT NULL DEFAULT '[]'（0012 迁移）：过滤规则 JSON，见 §4.4
  created_at       INTEGER NOT NULL,
  updated_at       INTEGER NOT NULL,
  CHECK ((proxy_mode = 'proxy') = (proxy_id IS NOT NULL))
) STRICT;
CREATE INDEX feeds_due    ON feeds(next_fetch_at) WHERE enabled = 1;
CREATE INDEX feeds_folder ON feeds(folder_id);

CREATE TABLE entries (
  id            INTEGER PRIMARY KEY,
  feed_id       INTEGER NOT NULL REFERENCES feeds(id) ON DELETE CASCADE,
  dedupe_key    TEXT    NOT NULL,
  url           TEXT,
  title         TEXT    NOT NULL,
  author        TEXT,
  content_html  TEXT,                     -- 已清洗
  summary_text  TEXT,                     -- 纯文本，≤ 500 字符
  enclosures    TEXT,                     -- JSON 数组 [{url,type,length}]
  content_hash  BLOB    NOT NULL,         -- 用于检测更新
  published_at  INTEGER,
  updated_at    INTEGER,
  first_seen_at INTEGER NOT NULL,
  sort_at       INTEGER NOT NULL,         -- min(published_at, first_seen_at)，防未来时间置顶
  read_at       INTEGER,
  starred_at    INTEGER,
  UNIQUE (feed_id, dedupe_key)
) STRICT;
CREATE INDEX entries_timeline ON entries(sort_at DESC, id DESC);
CREATE INDEX entries_feed     ON entries(feed_id, sort_at DESC, id DESC);
CREATE INDEX entries_unread   ON entries(feed_id, sort_at DESC, id DESC) WHERE read_at IS NULL;
-- 迁移 0008_unread_timeline.sql：全局未读时间线翻页（未读下一页约 148–177µs → 34µs）
CREATE INDEX entries_unread_timeline ON entries(sort_at DESC, id DESC) WHERE read_at IS NULL;
CREATE INDEX entries_starred  ON entries(starred_at DESC, id DESC)      WHERE starred_at IS NOT NULL;

-- 被清理/删除的条目，防止源中旧条目“复活”为未读
CREATE TABLE entry_tombstones (
  feed_id    INTEGER NOT NULL REFERENCES feeds(id) ON DELETE CASCADE,
  dedupe_key TEXT    NOT NULL,
  deleted_at INTEGER NOT NULL,
  PRIMARY KEY (feed_id, dedupe_key)
) STRICT, WITHOUT ROWID;

-- GitHub
CREATE TABLE github_token (
  id             INTEGER PRIMARY KEY CHECK (id = 1),
  token_enc      BLOB    NOT NULL,
  last4          TEXT    NOT NULL,
  login          TEXT,
  state          TEXT    NOT NULL CHECK (state IN ('valid','invalid','unchecked')),
  validated_at   INTEGER,
  rate_limit     INTEGER,
  rate_remaining INTEGER,
  rate_reset_at  INTEGER,
  cooldown_until INTEGER,
  updated_at     INTEGER NOT NULL
) STRICT;

CREATE TABLE github_repos (
  id             INTEGER PRIMARY KEY,
  gh_id          INTEGER UNIQUE,            -- GitHub repo id（改名不变）
  owner          TEXT    NOT NULL,
  name           TEXT    NOT NULL,
  default_branch TEXT,
  is_private     INTEGER NOT NULL DEFAULT 0,
  checked_at     INTEGER,
  created_at     INTEGER NOT NULL,
  UNIQUE (owner, name)
) STRICT;

CREATE TABLE github_sources (
  feed_id       INTEGER PRIMARY KEY REFERENCES feeds(id) ON DELETE CASCADE,
  repo_id       INTEGER NOT NULL REFERENCES github_repos(id) ON DELETE CASCADE,
  kind          TEXT    NOT NULL CHECK (kind IN ('releases','commits','tags')),
  branch        TEXT,                       -- commits 用
  branch_mode   TEXT    NOT NULL DEFAULT 'default' CHECK (branch_mode IN ('default','pinned')),
  backfilled_at INTEGER,
  UNIQUE (repo_id, kind, branch)
) STRICT;

-- 公开集合
CREATE TABLE collections (
  id               INTEGER PRIMARY KEY,
  slug             TEXT    NOT NULL UNIQUE COLLATE NOCASE,
  title            TEXT    NOT NULL,
  description      TEXT,
  enabled          INTEGER NOT NULL DEFAULT 0,
  show_content     TEXT    NOT NULL DEFAULT 'summary'
                           CHECK (show_content IN ('title','summary','full')),
  hide_source_urls INTEGER NOT NULL DEFAULT 1,
  noindex          INTEGER NOT NULL DEFAULT 1,
  publish_opml     INTEGER NOT NULL DEFAULT 0,
  max_items        INTEGER NOT NULL DEFAULT 50 CHECK (max_items BETWEEN 1 AND 500),
  created_at       INTEGER NOT NULL,
  updated_at       INTEGER NOT NULL
  -- 0003_publish_feeds.sql 追加：publish_feeds INTEGER NOT NULL DEFAULT 1
) STRICT;
CREATE TABLE collection_feeds (
  collection_id INTEGER NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
  feed_id       INTEGER NOT NULL REFERENCES feeds(id)       ON DELETE CASCADE,
  PRIMARY KEY (collection_id, feed_id)
) STRICT, WITHOUT ROWID;
CREATE TABLE collection_folders (
  collection_id INTEGER NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
  folder_id     INTEGER NOT NULL REFERENCES folders(id)     ON DELETE CASCADE,
  PRIMARY KEY (collection_id, folder_id)
) STRICT, WITHOUT ROWID;
```

### 4.3 关键规则
- **去重键**优先级：Atom `id` > JSON Feed `id` > RSS `guid`（原样，不透明）> 规范化 `link`（去 fragment、排序 query、去常见追踪参数）> `SHA-256(title + published)`。`feed-rs` 的 `Entry.id` 在无 id 时会生成哈希，需区分“源提供的 id”与生成值。
- **插入**：`(feed_id, dedupe_key)` 已存在 → 若 `content_hash` 变化则更新内容，不改读状态；存在 tombstone → 跳过；`published_at` 早于保留窗口 → 跳过。
- **保留**（默认，`settings` 可改）：已读且未星标 60 天、未读 180 天后删除并写 tombstone；星标永久。tombstone 保留 400 天。
- **私有仓库**：`github_repos.is_private = 1` 的子源在公开查询中强制排除，且 UI 禁止加入集合。
- **恢复订阅**（`enabled` 0→1，含解除自动暂停）清除 `last_error`，避免旧错误在恢复后继续显示。
- **公开集合成员** = `collection_feeds` ∪ （`collection_folders` 下的全部 feeds），排除 `enabled=0` 的 feed 与私有仓库子源。

### 4.4 关键词过滤
- 每个订阅可配置黑名单（默认关闭），不写在任何驱动里：`entries::upsert` 在写入前统一求值，RSS/Atom、GitHub、NodeSeek 等所有来源走同一路径；过滤规则变化时 `store::feeds::update` 清空 `filtered_entries` 与 HTTP 缓存、对已存条目立即重算并安排重新抓取。
- 规则字段：`target`（`title_content`、`title`、`content`、`author`、`url`；GitHub 订阅另有 `github_repo`、`github_kind`、`github_branch`）、`match`（`contains` / `not_contains`）、`value`（逗号分隔的或列表，每段可为布尔表达式或字面关键词）。`title_content` 把标题与正文文本用换行合并后对整条表达式求值，可匹配标题或正文中的关键词以及跨两处的 `and` 组合。任意一条规则命中即隐藏（黑名单）。
- 值语法：按引号外的逗号 `,` 分段，段间为 OR，任一段命中即命中；每段去掉首尾空白后，含圆括号、引号或独立的 `and` / `or`（不区分大小写）时按布尔表达式解析（支持括号、单/双引号，引号内的 `and` / `or` 按普通关键词处理），否则整段作为字面关键词并保留内部空格。匹配为目标文本与小写关键词的子串包含；`not_contains` 对整条值的匹配结果取反。保存时去掉各段首尾空白并按段（忽略大小写）去重，保留首次出现的顺序与写法；整条值不超过 1024 字符；空分段或非法表达式保存时返回 422 `invalid_filter`。
- 命中条目从 `entries` 移入 `filtered_entries`（标题、URL、订阅、过滤时间、命中的具体词 JSON：目标、匹配方式与命中的逗号分段词；随订阅删除级联），从阅读器、计数与公开页消失，并在「设置 → 已过滤」列出；`seen_keys` 包含该表，NodeSeek 网页抓取不会反复抓取已过滤帖子。关闭或修改规则时清空 `filtered_entries` 并重新抓取，使不再匹配的条目恢复。已过滤页面支持勾选和多选，右侧的删除按钮通过 `POST /filtered/delete` 删除所选记录并写入 `entry_tombstones`，后续抓取不会重新加入。

---

## 5. 抓取子系统

### 5.1 调度器
- 单个 tokio 任务，每 30 s（或被“立即刷新”唤醒）查询 `feeds_due`：`enabled=1 AND next_fetch_at <= now` 且排除已在 `inflight` 中的订阅，`ORDER BY next_fetch_at LIMIT 64`（避免慢主机队头阻塞其他健康订阅）。
- 已在途的 feed 记于内存 `HashSet` 防重复派发；新建订阅首抓期间短时延后 `next_fetch_at`，确保由创建请求独占首抓与失败回滚。
- 并发：全局 `Semaphore(FETCH_CONCURRENCY)` + 每主机 `Semaphore(FETCH_PER_HOST)`（`Mutex<HashMap<host, Arc<Semaphore>>>`，无人持有时回收）；先取主机许可再取全局许可，避免同一主机（如 GitHub）的排队任务占住全局名额；同一订阅在途时不会重复派发，在途标记由 guard 释放（任务 panic 也不会卡住该订阅）。调度循环每 30 s 或任一抓取完成后取出最多 64 个非在途到期订阅。
- 手动刷新：单 feed 30 s 内最多一次；“全部刷新”只是把 `next_fetch_at` 置为 now。

### 5.2 下一次抓取时间
```
base     = interval_override ?? settings.default_interval (3600 s)
observed = 近 14 天有发布时间的条目的到达间隔中位数（≥3 条才启用；无日期条目一律记为抓取时刻，不参与）
target   = interval_override ?? clamp(observed / 2, 60 s, 86400 s) ?? base
floor    = max(ttl_floor, Cache-Control max-age, Expires) // 不早于；no-cache/no-store 覆盖 Expires
next     = now + clamp(max(target, floor) ± 10% 抖动, max(lo, floor), cap)（自适应时 lo = 60 s，负抖动不击穿 floor）
```
失败：`Retry-After` 最优先；429/503 无该头 → 5 min 起指数退避（×2，上限 6 h）；其他错误同样退避；`error_count ≥ 10` 且最近一次成功 > 7 天 → 自动暂停，写 `paused_reason`，UI 显示。成功 → `error_count = 0`。网络设置变了（默认代理改变、某个代理被编辑）→ 所有启用且出错中的订阅立即重试，不等退避：失败的原因可能已经消失。

### 5.3 单次抓取流程
```
safehttp.get(url, proxy, {If-None-Match, If-Modified-Since})
  304 → 更新 last_fetched_at / next_fetch_at，结束
  200 → 读取 body（解压后 ≤ FETCH_MAX_BODY）
      → body_hash = SHA-256(二进制版本, 最终 URL, body)；与上次成功入库的相同 → 按 304 处理（仍更新 ETag/Last-Modified），跳过解析、清洗与写入；版本参与哈希，升级后每个订阅会重新处理一次
      → 编码：HTTP charset > XML 声明 > BOM > UTF-8（feed-rs 内部处理 + 预检）
      → feed-rs 解析（拒绝带内部子集 `[` 或 `<!ENTITY` 的 DOCTYPE，放行 RSS 0.91 的纯 `PUBLIC` DOCTYPE；条目上限 1000；仅当 feed-rs 因空 Atom 文本元素报 `MissingContent` 时，线性扫描剔除空的 `content/summary/title/subtitle/rights`（含仅空白、注释、空 CDATA）后重试一次）
      → 每条：规范化 → 相对链接以 entry/feed base 解析 → ammonia 清洗 → 纯文本摘要
      → Writer 事务：upsert entries、更新 feed 元数据与 ETag/Last-Modified
  永久重定向(301/308) → 连续 3 次一致后更新 feeds.url
  4xx/5xx/网络错误 → 退避（§5.2）
```
- 修改 `retain_unread_days` 时清空所有订阅的 ETag、Last-Modified 与 `body_hash`：新窗口纳入的旧条目不能被 304 或响应体缓存挡住，下一次抓取会重新解析。

### 5.4 safehttp（出站抓取）
- 只允许 `http`/`https`；端口默认仅 80/443（`FETCH_ALLOW_PORTS` 追加）；URL ≤ 8 KiB；拒绝 userinfo。目标地址不做限制（回环、私网、链路本地与云元数据地址均可访问），网络访问控制由部署方负责。
- **直连**：reqwest 自定义 `dns_resolver`：解析 A/AAAA 并把结果交给连接器（SNI/Host 保持原域名）；空结果视为错误。
- **重定向**：自定义 `redirect::Policy`，≤ 3 跳，每跳重新校验 URL；跨主机时 reqwest 默认剥离 `Authorization`/`Cookie`。
- **代理**（命名代理实体；例如 `127.0.0.1:1080`、同 compose 网络的 sidecar）：
  - `http`/`https`：目标主机名由代理解析，应用做 URL 校验。
  - `socks5`：**本地解析并以 IP 发送给代理**（真正的 local-DNS 语义）。
  - `socks5h`：代理端解析（防 DNS 污染/泄露），URL 校验同 http 代理。
  - 失败 fail-closed，绝不静默直连。
  - 实现：每个代理配置一个缓存的 `reqwest::Client`（键 = proxy_id + updated_at）。
  - ✅ **M1 Spike 结论**：reqwest 0.13.5 的 `socks5://` 模式在连接代理前调用 client 的自定义 `dns_resolver`，并以解析出的 IP（ATYP=1/4）发起 CONNECT；`socks5h` 发送域名（ATYP=3）。约束：resolver 绝不返回空列表（否则 reqwest 回退为把主机名交给代理）。测试 `src/safehttp/tests.rs` 用进程内假 SOCKS5 服务器验证：`socks5` 把解析出的 IP 交给代理，`socks5h` 发送域名。
  - 重定向改为**手动跟随**（`redirect::Policy::none()`）：每跳 `check_url`；离开原 origin 时丢弃全部附加请求头（含 `Authorization`、条件请求头）；全部为 301/308 时标记 `permanent_redirect`。
- **资源限制**：连接 10 s、总 20 s（可配）、响应头 64 KiB、解压后 body 上限（流式计数）、gzip/br/deflate 解压。
- **请求头**：不发送 Cookie；不发送 Referer。
- **User-Agent**（`src/safehttp/ua.rs`）：
  - 内置默认 `NanoRSS/<ver> (+https://github.com/DejavuMoe/NanoRSS)`：产品名加版本，括号里是说明来源的项目主页，这是 Feed 阅读器的通行写法。如实表明身份，不冒充浏览器。
  - 三级取值：订阅自己的 `feeds.user_agent` → 全局设置 `settings.user_agent` → 内置默认。订阅默认不设（跟随全局）。NodeSeek 订阅例外：未设置自己的 UA 时使用内置兼容 UA `Mozilla/5.0 (compatible; NanoRSS/<ver>)`，不跟随全局设置；`GET /settings` 以只读字段 `nodeseek_user_agent` 返回它供界面显示。只能逐个订阅设置，批量接口不接受该字段。
  - 订阅自己的 UA 用于以该订阅名义发出的全部请求：抓取 Feed、网站图标（§5.6）、文章全文（§5.7）。不属于任何订阅的请求（发现订阅源、代理测试、GitHub REST）用全局 UA。
  - 校验：去掉首尾空白后为空表示"未设置"；否则只允许可打印 ASCII（0x20–0x7E），最长 512 字节。因此值里不可能有 CR/LF，无法注入请求头。库里存的值读取时再校验一次，不合格就退回默认。
  - UA 不是机密，明文存储；跨 origin 重定向时保留（其他附加请求头仍然丢弃）。
  - 订阅的 UA 改变 → 该订阅立即重试；全局 UA 改变 → 出错中的订阅立即重试（同 §5.2 的网络设置变更）。
  - 换 UA 解决不了所有 403：站点防火墙还会看来源 IP（机房、代理出口）和 TLS 指纹。`POST /feeds/{id}/test` 用来在保存前验证某个网络加 UA 的组合是否可行。
- **日志脱敏**：URL query 中的 `token|key|secret|password|sig|code|auth` 值、userinfo、`Authorization`、代理密码。

### 5.5 HTML 清洗（ammonia）
- 允许：`p br hr h1-h6 blockquote pre code em strong b i u s sub sup small ul ol li dl dt dd a img figure figcaption table thead tbody tfoot tr th td caption picture source video audio details summary abbr cite q time mark del ins`。
- 属性：`a[href title]`、`img[src alt title width height]`、`source[src srcset type media]`（`srcset` 一律丢弃：每个候选地址都要逐个校验）、`video/audio[src controls poster]`、`td/th[colspan rowspan]`、`time[datetime]`。
- URL scheme 仅 `http`/`https`（`mailto` 仅限 `a`）；相对 URL 先解析为绝对。
- `a` 强制 `rel="noopener noreferrer nofollow"`、`target="_blank"`；`img` 加 `loading="lazy" referrerpolicy="no-referrer"`，顺序固定。
- 图片 Referer 白名单：设置 `referrer_whitelist` 列出允许携带 Referer 的图片主机名（匹配自身及子域），默认 `i.111666.best`。存储的 `content_html` 不变，仍为 `no-referrer`；管理端条目详情（`content_html`、`full_html`）与公开页 HTML、RSS/Atom/JSON 输出在渲染时把命中主机的 `img` 改写为 `referrerpolicy="origin"`，浏览器只发送 NanoRSS 页面的 origin（不含路径）作为 Referer。
- 同一输入的输出必须完全相同：`content_hash`（§4.3）据此判断条目是否更新。ammonia 按每次新建的 `HashMap` 的顺序追加属性，两个属性的先后会随调用变化，所以输出统一成上面的顺序（v0.2.3 之前，带图片的条目在订阅更新时有一半概率被误判为已更新并重写）。
- 移除：script/style/iframe/object/embed/form/svg/math、所有 `on*`、`style`、`class`、`id`、`data-*`。
- 输入上限：单条正文 1 MiB，超出截断为纯文本摘要。

### 5.6 网站图标
- 目的：订阅名称前显示来源网站的图标，但浏览器不直接访问来源网站。图标由服务端获取、存入数据库（`feed_icons`，`migrations/0004_feed_icons.sql`），再从本站同源提供。
- 时机：一次成功的抓取之后把该订阅放进图标队列，由单个后台任务逐个处理，不占用抓取路径，失败不算订阅的错误。找到的图标 30 天后重查，没找到的 7 天后重查；重查没找到时保留旧图标。设置项 `fetch_favicons`（默认开）关闭后不再查找，界面改回字母块。
- 路由：与该订阅完全相同（直连 / 指定代理 / 默认代理），经 `safehttp`；代理不可用即失败，不回退直连。
- 查找：GET 站点首页（`site_url`，没有则用订阅地址的源），取 `<link rel="icon">`，其次 `apple-touch-icon`，最后 `/favicon.ico`；最多试 4 个地址。
- 接受：≤ 128 KiB，且按文件头识别为 PNG、GIF、JPEG、ICO 或 WebP。**不接受 SVG**（同源提供的 SVG 可以带脚本），也不信任响应的 `Content-Type`。
- 提供：`GET /api/v1/feeds/{id}/icon`（需要登录），`Content-Type` 为识别出的类型，带 `X-Content-Type-Options: nosniff`；地址带版本号（`Feed.icon`），所以 `Cache-Control: private, max-age=31536000, immutable`。这是 `/api/` 下唯一可缓存的响应。
- 修改订阅地址会丢弃旧图标。公开页面不显示图标。

### 5.7 全文
- 目的：很多 Feed 只给摘要。全文从文章自己的网页取得，与 Feed 提供的内容并存（`entries.full_html`、`entries.full_at`，`migrations/0005_fulltext.sql`），不覆盖 `content_html`。
- 默认遵循 Feed：订阅的 `fulltext` 开关默认关。两种触发方式：
  - 阅读时点「全文」（`POST /entries/{id}/fulltext`），失败返回 422 `no_fulltext` 并说明原因（网页的 HTTP 状态、没有找到正文等）；
  - 订阅开启「自动抓取全文」后，每次成功抓取之后由后台任务（与图标共用一个队列，逐个处理）为该订阅还没试过的条目各试一次，每次最多 20 篇，失败不重试、不算订阅的错误。
- 路由：与该订阅相同（直连 / 指定代理 / 默认代理），经 `safehttp`，不回退直连。
- 提取：`dom_smoothie`（Readability 的 Rust 移植，与 ammonia 共用 html5ever）；网页 ≤ 4 MiB，最多 30000 个节点，提取出的正文少于 200 个字符视为没有正文（登录墙、错误页）。
- 清洗：提取结果与 Feed 正文走同一个 `sanitize::html`（§5.5），相对地址按最终网页地址解析；超过 1 MiB 退回纯文本。SPA 只把 `content_html` 和 `full_html` 当作 HTML 渲染。
- 后来的一次失败不会清掉已经取得的全文。公开页面和公开订阅源只使用 `content_html`，不输出 `full_html`。

---

## 6. GitHub 源与 NodeSeek 源

### 6.1 添加流程
1. 输入 `owner/repo` 或 GitHub URL → 规范化。
2. 有 Token：`GET https://api.github.com/repos/{owner}/{repo}` 取 `id`、规范大小写的 `full_name`、`default_branch`、`private`（私有仓库直接拒绝，404 → `repo_not_found`）；REST 不可用（无 Token、失效、限流、网络错误）时退化为无 Token 路径：`default_branch` 留空（commits 子源用 `commits.atom` 默认分支）。
3. 用户勾选子源：`releases`（默认✓）、`commits`（默认✓，默认分支或指定分支）、`tags`（默认✗）。
4. 每个子源建一条 `feeds(kind='github')` + `github_sources`；同一仓库共享 `github_repos` 行。标题固定为 `owner/repo · Releases|Commits (branch)|Tags`（抓取时不被 Atom 标题覆盖）。
5. 每个子源立即抓取一次 Atom 以验证存在性；任一失败则整体回滚（`fetch_failed`），不留残余。
6. 首次回填：有 Token 时用 REST（releases 30 条、commits 50 条），只补充 Atom 窗口中没有的条目；**tags 不回填**（REST tag 列表没有日期，会打乱排序）。无 Token 只取 Atom 窗口。
7. 去重键由条目链接推导，Atom 与 REST 一致：`gh:commit:<sha>`、`gh:tag:<tag>`（`/releases/tag/<tag>`）；仓库改名不影响去重。

### 6.2 抓取
- 快路径：`https://github.com/{o}/{r}/releases.atom`、`/tags.atom`、`/commits/{branch}.atom`（或 `/commits.atom`），条件 GET，走 safehttp（同普通 Feed，**不带 Token**，不消耗 API 额度）。
- REST 仅用于：添加时校验、首次回填、每 24 h 刷新仓库元数据（改名/转私有/默认分支变化）。改名或默认分支变化 → 更新子源 Atom URL、标题与分支（清空条件请求缓存）；无 Token 时添加的仓库在配置 Token 后的首次刷新中补全 `gh_id` 与默认分支。
- 仓库转为私有（或元数据接口 404，无法区分时按不再公开处理）→ 子源自动退出所有公开集合并在 UI 提示。

### 6.3 Token（单个全局）
- 设置页粘贴 → `GET /user` 校验 → 存 `token_enc`、`last4`、`login`；之后界面只显示 `****last4`。
- 引导文案：fine-grained PAT，Repository access = `Public repositories (read-only)`，不加权限，90–180 天过期。
- 仅当请求主机为 `api.github.com` 时附加 `Authorization: Bearer`；由专用 `github::Client` 负责，Feed 抓取路径无法拿到 Token。
- 从响应头更新 `rate_*`；`401` → `state='invalid'`，停止 REST 调用并在 UI 告警；`403/429` → 按 `Retry-After` / `x-ratelimit-reset` 写 `cooldown_until`；REST 不可用时一切退化为 Atom。
- GitHub 请求遵循对应子源 feed 的代理选择（Atom）与全局默认代理（REST）。

### 6.4 NodeSeek 源
- 两种来源，URL 由驱动固定，编辑器只读：`rss` 使用 `https://rss.nodeseek.com/`，走普通 Feed 抓取流程；`web` 使用 `https://www.nodeseek.com/?sortBy=postTime`（按帖子发布时间排序），由 `src/fetch/nodeseek_web.rs` 抓取网页。
- `feeds.kind` 仍为 `feed`，另由 `feeds.nodeseek_mode` 标记 `rss` / `web`；默认 User-Agent 为 `Mozilla/5.0 (compatible; NanoRSS/{version})`（NodeSeek 的 Cloudflare 规则接受该形式，拒绝伪装 Chrome/Firefox 的声明），仍可在订阅设置中覆盖；清空订阅自己的 UA 时回到该默认值，不跟随全局设置。
- 网页抓取流程：每次刷新先取排序首页，解析 `li.post-list-item`（跳过置顶，去重键 `id:{帖子 ID}`，规范链接 `/post-{id}-1`），过滤掉已有条目与 tombstone。首次成功抓取取首页前 20 篇，并把其中最小的数字帖子 ID 写入 `feeds.nodeseek_cursor`；之后只考虑 ID >= cursor 的未见帖子，因此订阅时首页上更旧的帖子不会回填，首抓失败的帖子（ID >= cursor）与之后的新帖仍会被抓取。每次最多取 20 篇，最多 4 篇并发（`WEB_CONCURRENCY`），每篇解析标题、作者、发布时间和首帖 `article.post-content`，与普通 Feed 一样经 `sanitize::html` 清洗并生成摘要；评论不进入正文。解析与清洗走全局 `crate::heavy` 许可，控制瞬时内存。
- 抓取首页与帖子页使用 `SafeHttp::get_reusing` 的复用客户端（每主机最多 4 条空闲连接，仅 NodeSeek 批次使用）；普通抓取仍使用不保留空闲连接的客户端。
- 首页每次刷新都重新解析，不仅凭响应体哈希跳过，否则超过一批的新帖或上次失败的帖子页会因首页未变化而永远不再抓取；首页没有帖子或本批新帖全部抓取失败时按抓取失败记录并退避。成功时保存首页 `body_hash`、`site_url` 与固定标题 `NodeSeek`。
- 订阅创建 `POST /nodeseek/feeds` 只校验并保存，随后立即返回 201；首次抓取在后台任务运行（`/system/status` 的 `fetching` 可见），失败时删除订阅。已有网页订阅由 0011 迁移按已存条目/墓碑的最小帖子 ID 初始化 cursor。
- Cookie：仅 `web` 模式可用，可选，最长 8192 字节可打印 ASCII；使用 keyring 以 AAD `feeds` / `cookie_enc` / `{feed_id}` 加密存入 `feeds.cookie_enc`，API 只返回 `nodeseek.has_cookie`，不返回 Cookie 本身。抓取首页与帖子页时通过 `safehttp` 带上该 Cookie，因此登录用户可见的权限帖（内版）也会出现在首页并被抓取。跨源重定向由 `safehttp` 清除 Cookie。`rss` 模式携带非空 Cookie 返回 422 `invalid_cookie`。
- 添加：`POST /nodeseek/feeds`，请求体 `{ mode: "rss"|"web", cookie?, folder_id?, proxy_mode?, proxy_id? }`；校验并保存后立即返回 201，首次抓取在后台运行，失败则删除订阅；重复 URL 返回 409 `duplicate`，非法模式或 Cookie 返回 422。网页抓取的订阅隐藏「测试抓取」和「自动抓取全文」；两者 URL 均不可修改（`url_fixed`）。

---

## 7. 公开集合（Collection）

### 7.1 路由（同域，`/p/` 前缀）
| 路径 | 输出 |
|---|---|
| `GET /p/{slug}` | HTML（服务端手写渲染，零 JS；每页 30 条） |
| `GET /p/{slug}/feed.xml` | RSS 2.0（仅 `publish_feeds=1`） |
| `GET /p/{slug}/feed.atom` | Atom 1.0（仅 `publish_feeds=1`） |
| `GET /p/{slug}/feed.json` | JSON Feed 1.1（仅 `publish_feeds=1`） |
| `GET /p/{slug}/subscriptions.opml` | OPML（仅 `publish_opml=1`） |
| `GET /p/{slug}?before={cursor}` | HTML 翻页；cursor 为 `{sort_at}.{条目标识}`，不含内部 ID |
| `GET /p/{slug}/{sort_at}-{条目标识}` | 单篇文章页（HTML，零 JS；`show_content=title` 时 404） |
| `GET /p/style.css` | 公共样式（slug 不能含 `.`，不会冲突） |

### 7.2 行为
- `enabled=0` 或 slug 不存在 → 统一 404（不区分）。
- slug：默认 `base32(16 随机字节)` 小写；可自定义 `[a-z0-9-]{3,64}`，保留字黑名单；支持“轮换 slug”。
- 输出字段由 `PublicEntry` 投影决定：标题、链接（`hide_source_urls` 时仍保留文章链接，但隐藏 feed URL/site URL）、作者、时间、内容（按 `show_content`）、来源 feed 显示名。**绝不**输出读/星标状态、内部 ID、错误信息、代理信息。
- 渲染：不引入 askama 等模板引擎（省依赖与体积），`src/public/` 用转义辅助函数手写 HTML/XML；链接只输出 http(s)；条目 ID 为 `tag:nanorss,2026:{SHA-256(feed_url, dedupe_key) 前 16 字节}`，RSS `guid isPermaLink="false"`。
- feed 输出 `max_items` 条；`show_content`：`title` 只输出标题，`summary` 输出纯文本摘要，`full` 输出已清洗 HTML（无则退回摘要）。`hide_source_urls`（默认开）时不输出来源 feed/站点地址，只保留来源名称。
- OPML 需显式开启 `publish_opml`，且必然包含成员订阅地址（与 `hide_source_urls` 无关）。
- `publish_feeds`（默认开）关闭后，三种 feed 地址返回 404，HTML 页面不输出订阅链接导航和 `<link rel="alternate">`；页面本身照常提供。它与 `publish_opml` 相互独立。
- 缓存：`ETag` = 响应体 SHA-256 前 16 字节（内容即版本，无需额外维护）；`Cache-Control: public, max-age=60, stale-while-revalidate=300`；支持 304。
- 头：`X-Robots-Tag: noindex, nofollow`（`noindex=1` 时）；`Referrer-Policy: no-referrer`（白名单图片的 `referrerpolicy="origin"` 按元素覆盖，只发送页面 origin）；CSP `default-src 'none'; img-src https: http: data:; style-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`。
- `/p/*` 路由层**不挂会话中间件**，不读取任何 cookie。
- 简单限流：每 IP 每分钟 120 次（内存令牌桶，每秒回填 2 个；超出返回 429 + `Retry-After`）。客户端 IP 取法同登录限速（仅信任 `NANORSS_TRUSTED_PROXIES` 的 `X-Forwarded-For`）。
- `/p/` 下未知路径一律 404（包括 SPA 回退）；不认识的查询参数也返回 404。
- 单篇文章页：`show_content` 为 `summary`/`full` 时，列表标题链接到站内单篇页（地址同样只含 `sort_at` 与条目标识）；页面依次是返回列表链接、来源、标题、作者 · 时间 · 原文域名、内容（按 `show_content`），底部是与管理端阅读器相同的“上一篇 / 下一篇”卡片（上一篇＝列表中更新的一篇，两端显示“没有了”）。`show_content=title` 时没有单篇页，标题直接指向原文。条目不在集合可见范围内（订阅停用、仓库转私有、已清理）一律 404。
- 外链：离开 NanoRSS 的链接（原文、来源站点、正文里的链接、附件）一律新标签页打开（`target="_blank"` + `rel="noopener noreferrer nofollow"`）；站内链接（单篇页、翻页、上一篇 / 下一篇）留在当前页。
- 页脚：公开页面和管理端（设置导航底部、登录 / 初始化页底部）统一显示居中的 `Powered by [标志] NanoRSS`，链接到项目仓库；固定文案，不翻译。阅读侧栏不显示署名：每天使用的界面只放和阅读有关的东西。
- 语言：HTML 页面的界面文字（标题、日期分组、翻页、空状态）按 `Accept-Language` 选择简体中文或英文（都不匹配时用英文），并加 `Vary: accept-language`；feed/OPML 输出与语言无关。
- 管理界面：设置页目前只管理一个公开页面（“设置 → 公开页面”，即第一个集合）；数据模型与 API 仍支持多个集合。

---

## 8. 认证、会话与机密

### 8.1 密码
- argon2id，PHC 字符串存储。强度由 `NANORSS_PASSWORD_HASH` 选择：
  - `standard`（默认）：m=7 MiB、t=5、p=1，即 OWASP Password Storage Cheat Sheet 列出的等价配置中内存最小的一个（0.2.2 及以前为 m=19 MiB、t=2，同属该列表）；
  - `strong`：m=64 MiB、t=3、p=1，每次哈希的内存 × 轮数约为 `standard` 的 5 倍，登录瞬间多占约 57 MiB，超出 §1.3 的内存预算。
- 默认用 `standard` 的理由：单用户服务，哈希只在初始化、登录、改密码时计算，而且是叠加在当时全部内存之上的瞬时峰值；7 MiB 加上平时的常驻内存仍在 §1.3 的预算之内，而密码已要求 ≥ 12 字符。不再按机器内存自动降档，强度只由配置决定。
- 存储的哈希参数与当前配置不同时（升级或改配置，变强变弱都一样），下次登录成功后透明重哈希；该次登录的验证仍按旧参数计算。
- Argon2 与解析订阅、全文抽取共用一个全局许可（`crate::heavy`，一次只运行其中一个），防登录接口被用作内存 DoS，也让它们的瞬时峰值不叠加。
- 密码长度 12–1024；常见弱密码短表拒绝。
- 修改密码需旧密码，成功后撤销其他全部会话。

### 8.2 会话与 CSRF
- 会话 token 32 字节随机，库中只存 SHA-256；绝对过期 30 天，空闲过期 7 天。
- Cookie：`BASE_URL` 为 https → `__Host-nanorss=…; Path=/; Secure; HttpOnly; SameSite=Strict`；为 http（局域网/开发）→ `nanorss=…; Path=/; HttpOnly; SameSite=Strict` 并在 UI 顶部显示“未启用 HTTPS”警告。
- CSRF：会话绑定的 `csrf_token` 通过 `GET /api/v1/auth/state` 返回给 SPA，所有非 GET 请求须带 `X-CSRF-Token`；同时校验 `Origin`（或 `Sec-Fetch-Site: same-origin`）与 `BASE_URL` 一致。
- 登录限速：按 IP 与用户双维度，5 次失败后渐进延迟（1 s, 2 s, 4 s … 上限 60 s），计数持久化（窗口 1 h）；未知用户名执行 dummy hash（与真实哈希同参数、启动时不计算，避免冷启动与内存开销）；锁定期间返回 429 + `Retry-After`。改密接口的旧密码校验共用同一限速。
- 客户端 IP：仅当直连对端属于 `TRUSTED_PROXIES` 时采信 `X-Forwarded-For`，取最右侧非可信地址；IPv4-mapped 地址规范化。
- 会话 `last_seen_at` 最多每 5 min 写一次；过期会话与限速记录随每日维护清理。
- Origin 校验覆盖全部 `/api/v1` 非 GET 请求（含 setup/login）：`Origin` 必须等于 `BASE_URL` 的 origin；无 `Origin` 时要求 `Sec-Fetch-Site: same-origin`，两者皆无则拒绝（v0.1 管理 API 仅供同源 SPA 使用）。
- 登录成功轮换会话；登出 POST + CSRF。

### 8.3 机密存储（`secret` 模块）
- KEK：`KEK_FILE` 读取（32 字节；支持 raw/base64/hex）；缺失时生成 `${DATA_DIR}/kek`（0400）并 `WARN`：“KEK 与数据库同卷，仅防单独泄露 DB 文件”。
- DEK：首次启动生成，AES-256-GCM(KEK) 包裹存 `keyring`。启动时解包全部 DEK；KEK 不匹配则拒绝启动（明确报错，而不是让加密字段静默失效）。AES-GCM 与随机数均用 ring（已在依赖树中），不额外引入 aes-gcm。
- 字段加密：`Sealed = version(1B) | key_id(4B) | nonce(12B) | ciphertext+tag`；AAD = `"{table}.{column}:{row_id}"`。
- 覆盖字段：`proxies.password_enc`、`github_token.token_enc`（Feed 自定义认证头：规划中 / 未排期）。
- 内存中解密后的机密用 `zeroize`/`secrecy` 包装，`Debug` 输出 `***`。

### 8.4 安全响应头（管理端）
```
Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self';
  img-src 'self' https: http: data:; media-src https: http:; connect-src 'self';
  object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'
X-Content-Type-Options: nosniff
Referrer-Policy: no-referrer
Permissions-Policy: camera=(), microphone=(), geolocation=()
Cross-Origin-Opener-Policy: same-origin
Strict-Transport-Security: max-age=31536000   (仅 https)
Cache-Control: no-store                        (/api/v1/*)
```
说明：目前没有媒体代理，Feed 图片直接从源加载（默认 `referrerpolicy=no-referrer`；`referrer_whitelist` 命中的图片由渲染时改写为 `origin`），因此 `img-src` 放开 http/https；媒体代理（规划中 / 未排期）上线后收紧为 `'self'`（可配置）。

---

## 9. 管理端 API（`/api/v1`）

通用：JSON（请求体 ≤ 64 KiB，OPML 导入除外）；错误体 `{ "error": { "code": "snake_case", "message": "…" } }`；分页用不透明游标 `cursor`（base64url 编码的 `(sort_at,id)`）；前端类型手写于 `web/src/lib/api/types.ts`（与 Rust 结构体一一对应，由 API 集成测试固定 JSON 形状；放弃 ts-rs 以免引入构建期代码生成链）。

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/auth/state` | `{ needs_setup, authenticated, username?, csrf_token?, https }` |
| POST | `/auth/setup` | `{ setup_token, username, password }` |
| POST | `/auth/login` | `{ username, password }` |
| POST | `/auth/logout` | |
| POST | `/auth/password` | `{ current, new }`，撤销其他会话 |
| GET | `/counters` | 各 feed/folder 未读数、星标数 |
| GET | `/folders` | |
| POST | `/folders` | `{ name }` |
| PATCH | `/folders/{id}` | `{ name? }`（排序统一走 `PUT /folders/order`） |
| PUT | `/folders/order` | `{ ids }`：全部文件夹的完整顺序，单事务写成位置 0..n-1，返回新列表；缺少、未知或重复的 id 返回 422 `invalid_order`，不改任何位置 |
| DELETE | `/folders/{id}` | 其下 feed 变为未分类 |
| GET | `/feeds` | 列表（含 `status: {is, ...}` 结构化健康状态、错误、下次抓取时间；GitHub 子源附 `github: {owner,name,kind,branch,private}`；NodeSeek 订阅附 `nodeseek: {mode, has_cookie}`；关键词过滤附 `filter: {enabled, rules}`，见 §4.4） |
| POST | `/feeds/discover` | `{ url, proxy_mode?, proxy_id? }` → `{ candidates: [{url,title}] }`；本身是 feed 则返回自身，HTML 页面则解析 `<link rel=alternate>` |
| POST | `/feeds` | `{ url, folder_id?, proxy_mode?, proxy_id?, title?, user_agent?, fulltext?, interval?, enabled?, filter? }`；默认同步抓取一次（使用所传 UA/代理），失败则不保留并返回 422 `fetch_failed`；`enabled: false` 时跳过首抓直接暂停保存；重复 URL → 409 |
| GET | `/feeds/{id}` | |
| PATCH | `/feeds/{id}` | `{ title?, folder_id?, proxy_mode?, proxy_id?, enabled?, interval?, url?, fulltext?, user_agent?, filter? }`（`null` 清除）；仅在值实际变化时触发立即抓取，并在响应中返回 `refetch_scheduled`；`user_agent` 为 `null` 或空串表示跟随全局，不合格 → 422 `invalid_user_agent`；`filter` 为 `{enabled, rules: [{target, match, value}]}`，非法目标/语法 → 422 `invalid_filter`，变化时清空缓存、重算已存条目并抓取；恢复启用会清除自动暂停与旧错误并立即抓取。`url` 只适用于普通订阅（GitHub 子源与 NodeSeek 订阅 → 422 `url_fixed`）：经 `safehttp` 校验（422 `invalid_url`），已被其他订阅使用 → 409 `duplicate`；改动后锁定 `public_salt`、丢弃旧地址的 ETag / Last-Modified / body hash / 图标 / 待确认重定向并立即抓取，已有文章保留 |
| DELETE | `/feeds/{id}` | |
| POST | `/feeds/{id}/refresh` | 立即抓取；距上次抓取 < 30 s → 429，正在抓取 → 409 |
| POST | `/feeds/{id}/test` | `{ url?, proxy_mode?, proxy_id?, user_agent? }`，缺省的项取订阅已保存的值；按这组设置抓取一次并尝试解析，**不修改订阅，也不影响调度**，用于保存前验证。返回 `{ ok, status, elapsed_ms, error, user_agent }`：`ok` 表示拿到了可解析的 Feed；`status` 为 HTTP 状态（网络错误时为 `null`）；`error` 为网络错误或解析失败的原因（仅 HTTP 状态非 2xx 时为 `null`）；`user_agent` 为实际发送的值 |
| GET | `/feeds/{id}/icon` | 网站图标（§5.6）；没有 → 404。Feed 对象的 `icon` 为图标版本号，没有图标时为 `null` |
| POST | `/feeds/refresh` | 全部置为到期并唤醒调度器（每 60 s 一次） |
| PATCH | `/feeds/bulk` | `{ ids: [], folder_id?, proxy_mode?, proxy_id?, enabled? }`（1–1000 个，自动去重）；单个事务，任一 id 不存在则全部不改（422 `invalid_feed`）；返回更新后的 Feed 数组 |
| POST | `/feeds/bulk/delete` | `{ ids: [] }` → `{ deleted }`；已不存在的 id 跳过 |
| POST | `/feeds/bulk/refresh` | `{ ids: [] }` → 202 `{ scheduled }`；只对启用的订阅生效 |
| GET | `/entries` | `?view=all\|unread\|starred&feed_id&folder_id&cursor&limit(≤100，默认 page_size)&order=desc\|asc` → `{ items, next_cursor, newest_cursor }`（`newest_cursor` 为到达水位令牌，与 `order` 无关） |
| GET | `/filtered` | 最近 200 条被关键词过滤隐藏的条目：`[{id, feed_id, feed_title, title, url, filtered_at}]`，按过滤时间倒序 |
| GET | `/entries/{id}` | 含 `content_html`、`full_html` 与 `fulltext_tried` |
| POST | `/entries/{id}/fulltext` | 抓取文章网页并提取正文（§5.7），返回带 `full_html` 的条目；没有可用正文 → 422 `no_fulltext` |
| PATCH | `/entries/{id}` | `{ read?, starred? }` → 204 |
| POST | `/entries/mark-read` | `{ ids: [] }`（≤ 1000）或 `{ scope: {view,feed_id?,folder_id?}, before?: cursor }`；`before` 传列表的 `newest_cursor`（到达水位，兼容旧游标），之后到达的新条目（即使发布时间较早）一律保持未读 |
| GET | `/github/token` | `{ configured, last4, login, state, rate }` |
| PUT | `/github/token` | `{ token }` → `GET /user` 校验并保存；被拒 → 422 `invalid_token`，GitHub 不可达 → 502 `github_unreachable` |
| DELETE | `/github/token` | 204 |
| POST | `/github/repos` | `{ repo, sources: [{kind, branch?}], folder_id?, proxy_mode, proxy_id? }` → 201 子源 Feed 数组；`repo` 为 `owner/repo` 或 github.com URL；重复 → 409 |
| POST | `/nodeseek/feeds` | `{ mode: "rss"\|"web", cookie?, folder_id?, proxy_mode?, proxy_id? }` → 201 Feed，首次抓取在后台运行，失败时删除订阅；重复 URL → 409 `duplicate`；`mode` 非法 → 422 `invalid_mode`，Cookie 非法或 `rss` 携带 Cookie → 422 `invalid_cookie`（§6.4） |
| GET/POST | `/proxies` | `{ name, scheme, host, port, username?, password? }`；密码只写不读（响应仅含 `has_password`） |
| PATCH/DELETE | `/proxies/{id}` | 删除被 feed 引用或为默认代理 → 409 `in_use` |
| POST | `/proxies/{id}/test` | 经代理 GET `https://github.com/robots.txt`，返回 `{ ok, status, elapsed_ms, error }` |
| GET/PATCH | `/settings` | 全局默认代理、默认间隔、保留天数、快捷键开关、每页条数、是否获取网站图标（`fetch_favicons`）、全局 User-Agent（`user_agent`，`null` 或空串 = 内置默认，不合格 → 422 `invalid_user_agent`）、图片 Referer 白名单（`referrer_whitelist`，主机名数组，默认 `["i.111666.best"]`，规范化小写并去重；无效项 → 422 `invalid_referrer_whitelist`）。响应里另带只读的 `default_user_agent`（内置默认值）和 `nodeseek_user_agent`（NodeSeek 订阅默认兼容 UA），PATCH 不接受它们 |
| GET/POST | `/collections` | |
| GET/PATCH/DELETE | `/collections/{id}` | 含成员 `feed_ids`、`folder_ids`（整体替换）与 `publish_feeds`；`slug` 自定义，`rotate_slug: true` 换成新的随机地址；非公开仓库的子源拒绝加入（`private_feed`） |
| GET | `/opml/export` | `text/x-opml` 下载 |
| POST | `/opml/import` | 请求体即 OPML 原文（非 multipart），≤ 2 MiB；拒绝含内部子集的 DOCTYPE；返回 `{ imported, existing, failed }`；导入的 feed 不同步抓取，由调度器立即处理 |
| GET | `/system/status` | 版本、启动时间、在途抓取（`fetching`）、到期待抓取的订阅数（`queued`，含排队中和在途的；两者都为 0 表示抓取已追平，界面据此在后台抓取期间轮询订阅状态）、DB 大小、警告（KEK 同卷、未 https） |
| POST | `/system/backup` | `VACUUM INTO` 到 `${DATA_DIR}/backups/nanorss-<unix>.db`（0600）；机密仍为密文，恢复需同一 KEK |

非 API：`GET /healthz`（无鉴权，返回 `ok`），`GET /assets/*`（长期缓存），其余 `GET /*` 回退 SPA `index.html`（`/p/*`、`/api/*` 除外）。

---

## 10. 前端（`web/`）

### 10.1 技术
Svelte 5（runes）+ TypeScript 6 + Vite 8；pnpm；无 UI 框架、无 CSS 框架；手写 CSS（CSS 变量主题）。

构建后由 `web/scripts/precompress.mjs` 为 ≥ 1 KiB 的 JS/CSS/HTML/SVG/JSON 生成 `.br`（brotli 11）与 `.gz`（gzip 9）同名文件（仅在更小时保留），随 `web/dist` 一起嵌入。服务端按 `Accept-Encoding` 优先返回 br、其次 gzip，`Content-Type` 取原文件，并带 `Vary: Accept-Encoding`；运行时不做压缩，不增加 CPU 与内存开销。

构建期还有两个 Vite 插件缩小体积：`compactTokens` 缩短 CSS 自定义属性名；`compactClasses`（`web/scripts/compact-classes.ts`）缩短类名，`web/src/styles/classes.test.ts` 对照 `e2e/` 选择器校验，避免端到端用到的类名被改坏。两者都是为了让 JS+CSS gzip 留在 92 KiB 预算内（§1.3）。

### 10.2 结构
```
web/
  index.html                 图标 sprite（品牌标志 i-logo + Lucide）、读屏播报区
  public/favicon*.svg        品牌标志 favicon（亮 / 暗两版，按 prefers-color-scheme 切换）
  public/i18n/en.json        英文词表（中文 msgid 为键；运行时按需加载）
  src/
    main.ts  App.svelte      启动、鉴权分流、全局对话框
    lib/
      router.svelte.ts       history 路由：模式匹配、查询参数、<a> 拦截、按层级的视图过渡
      api/client.ts          fetch 封装：CSRF 头、401 → 登录页、错误类型
      api/types.ts           手写 API 类型
      i18n.svelte.ts         tr()/trc()，跟随浏览器或手动选择（只存本机）
      model/*.ts             纯状态模型（不依赖 Svelte 与 DOM，可直接 node --test）：entries（列表 / 文章 / 全文的判别联合状态）、
                             boot（启动阶段）、load（页面打开时读取的数据：加载中 / 就绪 / 失败）、feeds（订阅页的筛选、分组、选择修剪，
                             编辑表单与保存 / 测试抓取 / 重新订阅所发送的内容）、
                             settings（通用页表单与服务端设置的互转）、async（latest 序号、single 互斥、newest 只发最新、
                             optimistic 先显示后保存并可回退）、press（按下期间不做会改变布局的事：
                             字段错误等点击结束后再显示）、drafts（设置分区里未保存的表单，应用打开期间保留）、
                             public（公开页面的表单与「是否有改动」）、proxies（代理表单；保存时密码不发 / 发新值 / 发 null 清除）；
                             约定见各模块头部注释与 `model/purity.test.ts`（约束 model 不依赖 Svelte 与 DOM）
      stores/*.svelte.ts     session、data、entries、shell（对话框与阅读器动作）、drafts；entries、drafts 是 model 的 $state 包装
      task.svelte.ts         Task：一次只运行一个的操作及其 busy 状态
      ui.svelte.ts           原地确认（arm）、就地结果（flash）、toast、读屏播报、媒体查询（media）
      validate.svelte.ts     表单校验（原生约束 + 自定义错误文案）
      theme.svelte.ts  keyboard.ts  format.ts  options.ts  errors.ts
    reader/                  Sidebar、ListPane、Article、订阅状态
    routes/                  Login、Setup、Reader、Settings
      settings/              Feeds（及其 FeedEditor、BulkBar）Folders Github Opml Public Proxies Privacy General Account
    dialogs/                 添加订阅、命令面板、快捷键帮助
    ui/                      自有控件（按钮、下拉、开关、分段、数字框、分组行、加载失败块 Failure……）；不展开属性（§1.3）
    styles/tokens.css        设计令牌：唯一写原始值（颜色、字重、层级……）的文件；tokens.test.ts 约束两份样式表
    styles/app.css           应用样式；界面约定见 `docs/ui/foundations.md`
    styles/                  tokens.css（设计令牌）app.css
```

### 10.2.1 品牌标志
几何小写 **n** 的拱形罩住一个实心点。n 取自 Nano；拱形是一道订阅信号波，比通用 RSS 图标少一道，对应「nano」；实心点是信号源，也是阅读器里的未读点。始终为单色：亮色主题为 graphite 方块白色字形，暗色主题反相。不使用通用 RSS 图标作为品牌标志（`i-rss` 仍用于「订阅源」语义）。

### 10.3 路由
| 路径 | 页面 |
|---|---|
| `/login`、`/setup` | 登录 / 首次设置 |
| `/` → `/unread` | |
| `/unread`、`/all`、`/starred` | 阅读器（三栏） |
| `/folder/:id`（默认未读，`?view=all`）、`/feed/:id`（默认全部，`?view=unread`） | 阅读器（限定范围） |
| `…?entry=:id` | 打开文章（窄屏为独立视图；首次打开压栈，上下篇替换） |
| `/settings` | 设置（宽屏显示订阅分区；手机为分区索引） |
| `/settings/{feeds,folders,github,opml,filtered,public,proxies,general,account}` | 设置分区；`/settings/feeds?status=problems&edit=:id&folder=:id\|none` 直达异常订阅、编辑与按文件夹筛选；`/settings/filtered` 列出被关键词过滤隐藏的条目 |

### 10.4 交互
- 布局：≥ 1024 px 三栏（侧栏 / 列表 / 正文）；768–1023 px 两栏；< 768 px 单栏堆叠。
- 阅读侧栏：顶部是品牌，右侧三个图标按钮依次为主题（循环切换）、设置、添加订阅，下面是搜索；中间的视图与订阅树单独滚动；底部只在有订阅出错或停用时出现「{n} 个订阅异常」。设置和主题不放在订阅列表下面，订阅再多也不用滚动去找。
- 手机上的设置是两级堆栈：索引页的「返回阅读」与分区页的「‹ 设置」同一位置、同一样式，层级切换时只有文字变化；索引页大标题与分组卡片左缘对齐。
- 列表：游标分页；列表末尾在视口内停留 0.6 s 后自动加载下一页（IntersectionObserver），“加载更多”按钮保留。末尾区域高度固定且不作滚动锚点，加载不会让屏幕上的行移动。
- 确认：所有需要再确认的操作都在原地确认（触发控件原位出现“取消 / 确认”，焦点在取消，出现后 400 ms 内的点击不生效），没有确认浮层和确认对话框。批量退订也一样：批量栏里的「退订」原地变成「取消 / 确认退订」，旁边写明将删除几个订阅的文章，批量栏的文字一直写着已选几个。
- 失败：只有读取会话状态失败会挡住整个应用（启动失败卡片，标题「无法连接到 NanoRSS」，位置与登录卡片相同）。共享数据（订阅、文件夹、计数、设置、代理）按部分读取，某一部分没读到时，需要它的设置分区在原位显示失败块和「重试」，其他分区与阅读器照常可用；阅读器需要的部分没读到时，用一条带「重试」的 toast 说明（阅读器里没有对应的位置）。已经读到过的部分，之后刷新失败时保留屏幕上的内容。
- 打开设置时，共享数据加载超过 300 ms 就显示页面轮廓（骨架），不出现整屏空白；更短的等待什么都不显示。
- 添加订阅：先选驱动类型（当前 RSS/Atom、GitHub、NodeSeek），再在下方输入网址或选择驱动参数；GitHub 按仓库解析并显示子源，RSS/Atom 走发现与候选流程，NodeSeek 下方用分段控件选择 RSS / 网页抓取，网页抓取再显示可选的 Cookie 输入框；NodeSeek 不显示文件夹选择，网络设置与其他驱动一样放在可折叠的「网络设置」里。
- 订阅编辑器的关键词过滤：卡片右上角是默认关闭的「启用」开关；启用后右上角有「添加」按钮，每行第一行是目标下拉框、匹配方式下拉框（包含/不包含）和移除按钮，可自动换行的多行表达式输入框独占下一行并占满整行；目标按驱动提供（通用标题/正文、标题、正文、作者/链接，GitHub 另有仓库/类型/分支），只做黑名单，命中即隐藏，保存沿用订阅编辑器的保存按钮。输入框接受逗号分隔的多个关键词（任意命中）以及 `and` / `or` / 括号表达式，随内容自动增高层数，最多十行后内部滚动。设置导航「内容」下在 OPML 后增加「已过滤」页面，使用与订阅页一致的表格展示文章标题、完整 URL、命中的具体词和订阅标题，命中词显示在订阅标题前面，格式为目标 + 命中（`not_contains` 为不包含）+ 具体词；顶部有按标题或网址筛选的搜索框、右侧的订阅下拉框和删除所选记录的删除按钮，每行有复选框支持多选；订阅标题链接到 `/settings/feeds?edit=<feed_id>`，自动展开对应订阅的编辑设置。
- 反馈：结果就在眼前的不再提示；需要说一句的写在操作发生的位置（行内状态、标题下、设置项说明），数秒后恢复；toast 只用于结果不在当前画面里的情况（添加订阅成功）和没有落点的失败。
- 打开文章即标记已读（可在设置关闭）；乐观更新 + 失败回滚。
- 状态：加载 / 失败 / 就绪等状态用判别联合表示（`{ is: 'failed', error }`），不用多个布尔值拼凑；异步响应只有在请求仍是“最新一次”时才写回，
  所以切换范围、切换文章、关闭对话框之后到达的旧响应一律丢弃。忙碌状态只用 `aria-busy` 表达，样式由该属性驱动。
- 快捷键：`j/k` 下/上一篇，`n/p` 同 j/k 但不打开，`o`/`Enter` 打开，`v` 打开原文，`d` 抓取全文 / 切回 Feed 原文，`m` 切换已读，`s` 切换星标，`Shift+A` 当前范围全部已读（原地确认，再按一次执行），`r` 刷新，`g u`/`g a`/`g s` 跳转未读/全部/星标，`?` 帮助，`Esc` 关闭。输入框聚焦时禁用；设置可整体关闭（WCAG 2.1.4）。
- 未保存的设置：「通用」和「公开页面」用保存条提交。没保存就去别的分区或回到阅读器，表单留在内存里（`stores/drafts`），回到该分区时原样出现、仍是未保存，
  设置导航里该分区行尾写「未保存」；不弹确认。只存在于这一次页面加载：关闭或刷新前由浏览器的离开提示（`beforeunload`，只在有未保存修改时监听）询问，
  退出登录或会话过期时清空。回到分区时，表单里引用的订阅、文件夹、代理若已被删除则去掉（服务端会拒绝保存不存在的 id，而页面上已经没有可以取消勾选的那一行）。
  订阅编辑器、代理表单等小表单不保留，离开即放弃。
- 主题：跟随系统 + 手动切换（`localStorage`）。
- 语言：简体中文 / English，默认跟随浏览器，可在“通用”中切换（只存本机）。
- 命令面板：`Ctrl/⌘+K` 搜索订阅、文件夹与命令。
- 正文渲染：`{@html entry.content_html}` **仅限**该字段（服务端已清洗）；其它字段一律文本插值。

### 10.5 文案与术语
界面文案（中文是源文本，英文目录 `web/public/i18n/en.json` 以中文为键）遵守下面的约定。新增或修改文案时同时更新英文目录。

术语表：

| 概念 | 用词 | 不用 |
|---|---|---|
| 用户关注的一个源 | 订阅 | Feed、订阅源 |
| 订阅的网址 | 订阅地址 | Feed 地址 |
| 公开页面对外提供的 RSS / Atom / JSON Feed | RSS 输出（逐项列出格式时写 RSS、Atom 和 JSON Feed） | 订阅源 |
| 对外的只读页面 | 公开页面 | 公开页 |
| 订阅走哪条线路 | 网络（直连 / 代理 X / 跟随默认设置） | 线路、路由 |
| 「通用」里的全局线路 | 默认网络 | 默认代理 |
| 继承全局值 | 跟随默认设置 | 跟随全局设置、使用默认值 |
| 用户手动关掉抓取 | 停用（已停用、停用抓取） | 暂停 |
| 连续失败后服务端自动停止 | 自动暂停（已暂停） | 停用 |
| 重新开始抓取的按钮（不论停用还是暂停） | 恢复抓取（编辑器里的开关叫「启用抓取」） | — |
| 抓取间隔 | 自适应 / 固定间隔（分钟） | 「0 表示自适应」 |
| 取消订阅 | 退订 | 删除订阅 |
| 文件夹、代理、Token | 删除 | 移除 |

措辞与标点：

- 原地确认成对出现：「取消」/「确认<动作>」，例如「确认退订」「确认删除」「确认更换」。不用「保留订阅」这类反问式的取消。
- 并列的几项事实用「·」分隔（「12 个订阅 · 95 篇未读」「HTTP 200 · 85 ms」）；一句话里的分句仍用逗号。
- 只有一句的提示、说明、页头描述、空状态说明和按钮旁注释不加句号；两句及以上的段落每句都加句号。
- 中文与数字、拉丁字母之间加半角空格（「12 个订阅」「HTTP 403」「OPML 文件」），全角标点两侧不加。
- 占位符只写「例如 …」式的格式示例，不写继承值或现有值（它们看起来像已经填好的内容）；留空代表什么写在提示文字里。
- 服务端的英文错误不单独显示：已知错误码有自己的中文说法，内部错误这类通用错误只写中文、原文放在失败块里的小号等宽文字中；没有说法的错误码先写「请求没有成功」，原文放在其后的括号里（`lib/model/errors.ts`）。

---

## 11. 工程约定

### 11.1 目录
```
NanoRSS/
  mise.toml                工具链与任务（唯一入口）
  Cargo.toml  Cargo.lock   release 与 ci 两个配置（§1.3）
  build.rs                 确保 web/dist 存在（rust-embed 需要）
  migrations/              按编号的 SQL 迁移（`PRAGMA user_version`），登记在 src/store/migrate.rs
  src/
    main.rs  cli.rs  config.rs  secret.rs  opml.rs  testutil.rs
    store/                 mod.rs  migrate.rs  settings.rs  folders.rs  feeds.rs  entries.rs  reading.rs
                           collections.rs  proxies.rs  github.rs  icons.rs  maintenance.rs  scale_tests.rs
    safehttp/              mod.rs  addr.rs  resolver.rs  ua.rs  tests.rs   （代理在 mod.rs 内）
    fetch/                 mod.rs  schedule.rs  fulltext.rs  icon.rs  tests.rs
    feed/                  mod.rs  discover.rs  sanitize.rs  tests.rs
    github/                mod.rs  tests.rs
    auth/                  mod.rs  session.rs  throttle.rs
    public/                mod.rs  style.css  tests.rs   （手写渲染，无模板引擎）
    web/                   mod.rs  security.rs  static_files.rs  auth.rs  admin.rs  feeds.rs  reading.rs
                           collections.rs  github.rs  public.rs  api_tests.rs   （axum 路由，管理端 JSON API）
  web/                     Svelte SPA（`pnpm test` 为 `node --test`，见 §11.4）
  e2e/                     Playwright 浏览器测试与负载 / 内存测试（独立的包）
  docs/  compose.yaml  Dockerfile  .dockerignore
```
单 crate；超过约 15k 行再拆 workspace。

### 11.2 工具链（mise）
`mise.toml` 固定：`rust`（含 `x86_64/aarch64-unknown-linux-musl` targets、clippy、rustfmt）、`node`（LTS 26）、`pnpm`、`zig`、`cargo-zigbuild`。Windows 与 WSL 共用同一文件；**Rust 编译/测试在 WSL 进行**（Windows 未装 MSVC，rusqlite bundled 需要 C 编译器）。

主要任务：`mise run dev-server` 与 `dev-web`（axum + vite dev）、`build`、`musl`、`test`、`web-test`、`lint`、`e2e`、`load`、`docker`。

### 11.3 供应链
- `Cargo.lock`、`pnpm-lock.yaml` 入库；pnpm `minimumReleaseAge` = 7 天；CI 跑 `cargo deny`（许可证 + 漏洞）与 `pnpm audit`。
- Dockerfile 基础镜像以 tag+digest 直接写在 `FROM` 行（Dependabot 不更新 `ARG` 默认值里的镜像）；Dependabot 各生态冷却期 7 天，PR 标题带 Conventional Commits 前缀。
- 发布：buildx 多架构（amd64/arm64）、SBOM + provenance、cosign 签名（规划中 / 未排期）。

### 11.4 测试策略
| 层 | 内容 |
|---|---|
| 单元 | URL 校验（scheme/端口/长度/userinfo）、间隔计算、去重键、清洗白名单（含 XSS 语料）、Sealed 编解码、游标 |
| 集成 | 内存 SQLite + 本地 `axum` 假源：304、429+Retry-After、重定向逐跳校验、本地地址抓取、超大 body、DOCTYPE 拒绝、tombstone 防复活 |
| API | 会话/CSRF/Origin、setup 一次性、限速、公开页不泄露字段（快照测试） |
| 前端 | `svelte-check` 类型检查；状态模型用 `node --test`（`web/src/lib/model/*.test.ts`，不引入测试框架）；浏览器端到端用 Playwright（`e2e/`） |
| 性质 | `proptest`：空 Atom 文本、DTD 序言、调度边界、`redact`、清洗输出（详见 `docs/testing.md`） |
| 手工 | Docker 只读根启动、SOCKS5（本地 `microsocks`/`dante` 容器）联调 |

架构边界由机制强制，而非靠文字约定：`clippy.toml`（测试之外禁 `unwrap_used`/`todo`/`dbg_macro`/`unimplemented`）、`src/arch_tests.rs`（仅经 `safehttp` 出站、仅用 pnpm、Actions/Dockerfile SHA 固定、迁移编号连续、README 同步）与前端 `purity.test.ts` / `html.test.ts` / `a11y.test.ts`。

测试分层、性质测试约定与“修 bug 必带回归测试”规则见 `docs/testing.md`；贡献流程与 PR 检查见 `CONTRIBUTING.md`。

### 11.5 日志与错误
`tracing` + `tracing-subscriber`（text/json）；统一脱敏层在 `safehttp` 与 `error` 序列化处实施；对用户返回的错误不含内部细节。

---

## 12. 初始里程碑（已完成，存档）

v0.1 的实施顺序，全部达成；保留作为各模块验收标准的出处，不再维护。

| # | 里程碑 | 内容 | 验收 |
|---|---|---|---|
| M0 | 骨架 | mise、Cargo、Svelte、Dockerfile、迁移框架、`/healthz`、SPA 静态服务、安全头 | `mise run build` 通过；镜像可启动、只读根、healthcheck 绿 |
| M1 | safehttp + Spike | 地址表、resolver、重定向策略、代理客户端缓存、SOCKS5 本地解析 spike | 地址矩阵测试全绿；`socks5` 指向内网域名被拒 |
| M2 | 存储 + 抓取 | Writer、调度、解析、清洗、去重、保留、tombstone | 集成测试：304/429/去重/复活/超大 body |
| M3 | 认证 | setup token、登录、会话、CSRF、限速、改密、KEK/DEK | API 测试全绿 |
| M4 | 管理 API | folders/feeds/entries/counters/proxies/settings/opml | OPML 导出→导入往返一致 |
| M5 | 前端阅读器 | 路由、布局、列表/正文、快捷键、主题、设置页 | 桌面/移动手测清单 |
| M6 | GitHub | 仓库源、Atom 子源、Token 校验、回填、元数据刷新 | 无 Token / 有 Token 两路径均可用 |
| M7 | 公开集合 | CRUD、手写 SSR 页面、4 种 feed 输出、缓存、限流 | 字段泄露测试；输出经 feed-rs 回读校验（W3C Validator 无法在 CI 中运行，发布前手动校验一次） |
| M8 | 加固与发布 | 预算测量、compose 加固、README、镜像多架构 | 预算全部达标；安全基线 P0 清单逐项勾选 |

### 12.1 端到端验收（v0.1 基线）
1. `docker compose up` → 日志出现 setup token → 完成设置并登录。
2. 添加 Feed，二次抓取命中 304，不重复入库。
3. 429 + `Retry-After` 后 UI 显示下次重试时间。
4. 删除/清理后的条目不会因源仍包含而复活。
5. OPML 导出再导入，Feed 与文件夹一致。
6. 配置 SOCKS5 代理后抓取走代理；代理停止时抓取失败而非直连。
7. 添加 `cli/cli`：releases、commits 子源出现条目；无 Token 也能工作。
8. 公开集合输出 HTML/RSS/Atom/JSON Feed，响应中无读状态、无 feed URL（隐藏时）、无内部 ID，含 `noindex`。
9. 预算（§1.3）全部达标。

---

## 13. 待验证 / 风险（含已决事项）

| 项 | 处理 |
|---|---|
| reqwest `socks5` 是否走自定义 resolver | ✅ M1 已验证：会走（见 §5.4），升级 reqwest 时由测试兜底 |
| feed-rs 对 DOCTYPE/实体的处理 | **已处理（M2）**：解析前预扫描前 64 KiB，拒绝内部子集与 `<!ENTITY`（防实体膨胀/XXE）；纯 `PUBLIC` DOCTYPE 放行以兼容 RSS 0.91 |
| musl 下默认分配器性能 | 采用 `mimalloc`（仅 musl 目标），M8 对比内存预算。mimalloc 只在线程再次分配时回收别的线程释放给它的块，而一次抓取跨 worker / blocking / db-writer 三类线程，所以长驻线程在转入等待前调用 `collect_thread_heap()`（tokio `on_thread_park`、写线程队列排空时、每个 blocking 任务结束时），否则常驻内存停在各线程的峰值上。2026-12 用负载测试复测 musl 自带的 mallocng：峰值和空闲后都比 mimalloc 高（同配置 73.9 / 67.2 MiB），保留 mimalloc |
| rustls 的 TLS 提供者 | 用 ring（reqwest 以 `rustls-no-provider` 构建，`SafeHttp` 安装 ring 提供者）。rustls 0.23.48 起把 `ring::default_provider` 标为废弃，理由是 ring 不支持后量子密钥交换；提供者本身未变，代码以 `#[allow(deprecated)]` 显式保留。改用 aws-lc-rs 才有后量子密钥交换，但二进制和内存都会明显变大，与 §1.3 预算冲突，暂不切换；rustls 若移除 ring 提供者再重新评估 |
| zig 0.17 与 cargo-zigbuild 0.24 兼容性 | M0 验证，不兼容则回退 zig 版本 |
| 镜像 12 MB 预算 | M0 起每个里程碑测量 |
| 前后端类型漂移 | **已决定（M5）**：不用 ts-rs，手写 `types.ts`；`src/web/api_tests.rs` 固定 JSON 形状 |
| 网络文件系统检测（§3.1 `statfs` + `ALLOW_NETWORK_FS`） | **未实现 / 规划中**：目前只在 README/compose 中提示数据卷必须是本地文件系统，没有启动时检测 |
| 规模预算（§1.3 500 feeds / 50 万条目） | M8 起由 CI `scale` 作业用 `--profile ci`（release 优化、thin LTO）测量时间线各视图分页的 p95（`src/store/scale_tests.rs`） |

---

## 14. 安全基线核对（现行检查清单）

对照 `docs/research/03-security-opencode.md` P0 清单，v0.1 发布时首次核对，之后随实现更新。✅ 已实现并有测试/CI 兜底；🟡 部分实现或依赖部署方；⏭ 推迟（规划中 / 未排期）。

| P0 项 | 状态 | 落点 |
|---|---|---|
| 出站统一走 `safehttp`，仅 http/https，默认 80/443 | ✅ | `src/safehttp/`；GitHub REST、抓取、代理测试均经此 |
| 重定向逐跳复检、≤ 3 次、跨源删认证头 | ✅ | `MAX_REDIRECTS = 3`；GitHub Token 跨源丢弃测试 |
| 网络层阻断私网/metadata，不用 host 网络、不挂 docker.sock | 🟡 | compose 默认 bridge 网络、无 socket；网络层 ACL 由部署方配置（README 说明） |
| SOCKS5 仅全局可信配置；`socks5`/`socks5h` DNS 边界 | ✅ | 代理只能由管理员配置；`socks5` 本地解析并把 IP 交给代理；`socks5h` 由代理解析（推荐 warpsocks） |
| 体积/时间/并发上限 | ✅ | body 上限（压缩前后）、超时、抓取并发、条目数 `MAX_ENTRIES` |
| XML 拒绝 DTD 内部子集/实体 | ✅ | 解析前预扫描（§13） |
| HTML allowlist 清洗 | ✅ | ammonia，含 XSS 语料测试 |
| 标量字段上下文转义 | ✅ | SPA 只用文本插值；公开页手写渲染统一 `escape` |
| CSP（`default-src`、`frame-ancestors 'none'`、`base-uri 'none'`、`object-src 'none'`） | ✅ | 管理端无内联脚本故不需 nonce；公开页 `default-src 'none'`、零脚本 |
| 媒体代理 | ⏭ 规划中 / 未排期 | 目前图片直连源站（`no-referrer`，CSP `img-src https: http:`），见 §8 |
| Argon2id、修改密码要求旧密码 | ✅ | `src/auth/` |
| `__Host-` cookie、Secure、HttpOnly、SameSite；登录轮换 | ✅ | HTTPS 下 `__Host-nanorss` |
| CSRF token + Origin/Sec-Fetch-Site（含登录） | ✅ | `origin_guard` 覆盖全部 `/api/v1` 写请求 |
| 登录限速、dummy hash、Argon2 并发上限、改密撤销其他会话 | ✅ | `crate::heavy`（与解析、全文抽取共用的 `Semaphore(1)`）；API 测试 |
| Token/代理密码 AEAD；KEK 不入库不进日志 | ✅ | `secret.rs`（AES-256-GCM，AAD 绑定表/列/行） |
| GitHub Token 只发往 API 主机，跨主机不带 Authorization | ✅ | `api_tests.rs` 检查请求头 |
| 公开页默认关闭、独立投影、不暴露 feed URL/未读/内部 ID | ✅ | `PublicEntry`；泄露测试（M7） |
| 公开页独立域名 | ⏭ | 决策为同域 `/p/`（§11 决策 3）；`/p/` 不挂会话、不读 cookie、独立 CSP |
| 容器非 root、只读 rootfs、`cap_drop: ALL`、`no-new-privileges`、默认 seccomp | ✅ | `compose.yaml`；CI `image` 任务加固冒烟测试 |
| `/tmp` tmpfs、资源限制、日志轮转、无 shell 健康检查 | ✅ | `compose.yaml`（json-file 10m×3）；`HEALTHCHECK ["/nanorss","healthcheck"]` |
| SBOM + provenance；镜像签名；compose digest 固定 | 🟡 | 发布镜像附 SBOM 与 provenance（buildx attestations）；cosign 签名 ⏭ 规划中 / 未排期；README 建议生产环境按 digest 固定 |
| 依赖漏洞扫描、锁文件、Actions 最小权限与 SHA 固定 | ✅ | cargo-deny（advisories）、`pnpm audit`、Dependabot 告警与安全更新、`Cargo.lock`/`pnpm-lock.yaml`、全部 Action 按 SHA 固定，`permissions: contents: read` |
| 代码扫描、密钥扫描、私密漏洞报告 | ✅ | `codeql.yml`（Rust、TypeScript、workflow；PR、`master` 推送、每周）；GitHub 密钥扫描与推送保护；`SECURITY.md` |
| XSS/认证/资源限制/公开页泄露测试 | ✅ | 各模块测试；规模预算另有 `scale` 任务（§1.3） |

