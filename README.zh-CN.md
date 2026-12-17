# <img src="web/public/favicon.svg" width="32" height="32" alt="" align="top"> NanoRSS

[English](README.md) · **简体中文**

极其小巧、安全、快速的个人自托管 RSS 阅读器。一个静态 Rust 二进制、一个 SQLite 文件、一个容器。

[![CI](https://github.com/DejavuMoe/NanoRSS/actions/workflows/ci.yml/badge.svg)](https://github.com/DejavuMoe/NanoRSS/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/DejavuMoe/NanoRSS)](https://github.com/DejavuMoe/NanoRSS/releases)
[![License](https://img.shields.io/github/license/DejavuMoe/NanoRSS)](LICENSE)

![NanoRSS 阅读界面：订阅、文章列表和正文](docs/screenshots/zh-CN/reader.png)

<p align="center">
  <img src="docs/screenshots/zh-CN/reader-dark.png" width="42%" alt="深色主题">
  <img src="docs/screenshots/zh-CN/phone.png" width="13.1%" alt="手机布局">
  <img src="docs/screenshots/zh-CN/public.png" width="42%" alt="公开页面">
</p>

深色主题、手机布局和公开页面。

## 特性

- **单用户、零外部依赖**：SQLite（WAL）、静态 musl 二进制、distroless 镜像。CI 校验三项预算：
  - 镜像压缩后 ≤ 12 MiB；
  - 抓取 120 个订阅、抽取全文和登录时峰值内存 ≤ 30 MiB；
  - 冷启动 ≤ 300 ms。
- **安全抓取**：所有出站请求都经过同一个 `safehttp`：
  - 只允许 `http`/`https` 与配置的端口；
  - 重定向逐跳复检；
  - 有体积和超时上限。

  Feed HTML 用 allowlist 严格清洗，页面启用严格 CSP。
- **命名代理**：HTTP / HTTPS / SOCKS5 / SOCKS5h，可设全局默认，也可每个订阅单独选择。代理不可用时抓取直接失败，**绝不回退直连**。
- **GitHub 仓库源**：输入 `owner/repo` 即可订阅 Releases / Commits / Tags；可选一个只读 Token，用于回填历史和同步仓库改名。
- **NodeSeek 订阅源**：通过 RSS 或按发布时间排序的网页首页订阅 NodeSeek；网页抓取可选携带加密存储的 Cookie 以查看权限帖。
- **关键词过滤**：每个订阅可用逗号分隔的关键词黑名单（任一命中）或布尔表达式（支持 and/or、括号、引号）隐藏匹配文章，覆盖标题、正文、作者、链接及驱动字段；被过滤文章可在「设置 → 已过滤」查看。
- **全文抽取**：很多订阅只给摘要。点一下就从文章自己的网页取回全文，也可以按订阅开启自动抽取。正文与 Feed HTML 一样严格清洗，并和 Feed 自带的内容并存；请求经 `safehttp`，走该订阅自己的网络线路。
- **公开页面**：挑选订阅或文件夹，在 `/p/<地址>` 发布：
  - 只读网页（零 JavaScript），每篇文章有自己的阅读页，带上一篇 / 下一篇；
  - RSS / Atom / JSON Feed，OPML 可选。

  不会暴露阅读状态、内部 ID 或（默认）订阅地址。
- **阅读器本身**：
  - 简体中文 / English 界面，默认跟随浏览器；
  - 命令面板（`Ctrl/⌘+K`）和完整的键盘快捷键；
  - 专注阅读；
  - 文件夹、OPML 导入导出；
  - 暗色模式和手机布局。

## 快速开始

```bash
mkdir nanorss && cd nanorss
curl -fsSLO https://raw.githubusercontent.com/DejavuMoe/NanoRSS/master/compose.yaml
mkdir data && sudo chown 65532:65532 data    # 容器以 UID 65532 运行
docker compose up -d
docker compose logs nanorss                  # 首次启动会打印一次性 setup token
```

打开 `http://localhost:8080`，用日志里的 setup token 创建账户。

所有数据都在 `./data` 里，它必须位于本地文件系统（SQLite WAL 不支持 NFS / SMB）。如果日志里出现 `unable to open database file`，说明该目录对 UID 65532 不可写，执行上面的 `chown` 即可。

### 正式部署清单

1. **启用 HTTPS**：在前面放一个 TLS 反向代理，做法见[反向代理](#反向代理)。只有使用 `https://` 地址时，会话 cookie 才会带 `Secure` 并使用 `__Host-` 前缀。
2. **把密钥加密密钥（KEK）放在数据目录之外**：先生成文件，再取消 `compose.yaml` 里对应那一行的注释：
   ```bash
   openssl rand -out nanorss_kek 32
   sudo chown 65532:65532 nanorss_kek && sudo chmod 400 nanorss_kek
   ```
   不设置时，首次启动会自动生成 `data/kek` 并在状态页告警，因为这样备份 `./data` 就等于连密钥一起备份了。
3. **有计划地升级**：`compose.yaml` 固定了发布版本。升级时改掉镜像标签，再执行 `docker compose pull && docker compose up -d`。

### 反向代理

`compose.yaml` 只把 NanoRSS 发布在 `127.0.0.1:8080`，由宿主机上的反向代理负责 TLS。需要告诉 NanoRSS 它的外部地址，并允许它信任反代传来的 `X-Forwarded-For`：

```yaml
    environment:
      NANORSS_BASE_URL: "https://rss.example.com"
      NANORSS_TRUSTED_PROXIES: "172.16.0.0/12"
```

来自宿主机的请求会经容器所在 Docker 网络的网关到达容器，这个网关默认位于 `172.16.0.0/12` 内。这样设置后，登录限速和公开页限流才能拿到真实客户端 IP。

`172.16.0.0/12` 只是省事的默认值，范围偏宽：这个网段内任何能连到 8080 端口的对端都能自行设置 `X-Forwarded-For`；而 Docker 把网络分配到别处时（172 网段用完后的 `192.168.*`，或自定义的 `default-address-pools`）又会漏掉。若只想信任网关本身，任选一种做法：

**方法 A：查出当前网关**（不改 compose）

1. 启动：`docker compose up -d`。
2. 打印 NanoRSS 看到的网关，例如 `172.18.0.1`：
   ```bash
   docker inspect nanorss \
     -f '{{range .NetworkSettings.Networks}}{{.Gateway}}{{end}}'
   ```
3. 设置 `NANORSS_TRUSTED_PROXIES: "172.18.0.1"`，再执行一次 `docker compose up -d`。

网络存在期间地址不变；执行过 `docker compose down` 后 Docker 可能分配新的子网，需要重做第 2、3 步。

**方法 B：固定子网**（`down`/`up` 后依然不变）

1. 选一个空闲的 `/24`，不要与局域网、VPN 或其他 Docker 网络重叠（`docker network inspect $(docker network ls -q) -f '{{.Name}} {{range .IPAM.Config}}{{.Subnet}}{{end}}'` 可列出已占用的子网）。
2. 在 `compose.yaml` 中加入：
   ```yaml
   services:
     nanorss:
       environment:
         NANORSS_TRUSTED_PROXIES: "172.30.10.1"
       networks: [nanorss]

   networks:
     nanorss:
       ipam:
         config:
           - subnet: 172.30.10.0/24
             gateway: 172.30.10.1
   ```
   如果启用了 `warpsocks`，也把它放进同一网络（`networks: [nanorss]`）。
3. 重建：`docker compose down && docker compose up -d`。

无论哪种做法，端口都只发布在 `127.0.0.1`，确保没人能绕过反向代理直连。

**Caddy**（自动申请证书）：

```caddyfile
rss.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

**nginx**（证书由 certbot 申请）：

```nginx
server {
    listen 443 ssl;
    listen [::]:443 ssl;
    server_name rss.example.com;

    ssl_certificate     /etc/letsencrypt/live/rss.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/rss.example.com/privkey.pem;

    client_max_body_size 2m;    # OPML 导入

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }
}

server {
    listen 80;
    listen [::]:80;
    server_name rss.example.com;
    return 301 https://$host$request_uri;
}
```

### 镜像

`ghcr.io/dejavumoe/nanorss` 提供 linux/amd64 与 linux/arm64，附带 SBOM 和 provenance 证明。每个 [GitHub Release](https://github.com/DejavuMoe/NanoRSS/releases) 还附有静态二进制和 SHA-256 校验和。

| 标签 | 含义 |
|---|---|
| `latest` | 最新正式版本 |
| `vX.Y.Z` | 指定正式版本（如 `v0.1.2`）；`compose.yaml` 固定为最新的一个 |
| `edge` | `master` 最新通过 CI 的构建，用于尝鲜和测试 |

容器经过加固，不需要 shell：
- 以 65532 用户运行，根文件系统只读；
- 去掉全部 capabilities，并开启 `no-new-privileges`；
- 健康检查用内置的 `nanorss healthcheck`。

## 工作方式

```mermaid
flowchart LR
  browser["浏览器（Svelte SPA）"] -- "/api/v1 · 会话 + CSRF" --> api
  visitor["匿名访客 / 阅读器"] -- "/p/{slug} · 不读 cookie" --> public
  subgraph nanorss["nanorss 进程"]
    api["管理端 JSON API"] --> svc["服务层"]
    public["公开页面（服务端渲染，零 JS）"] --> proj["只用公开投影查询"]
    svc --> writer["单写线程"]
    svc --> readers["只读连接池"]
    proj --> readers
    writer --> db[("SQLite（WAL）")]
    readers --> db
    sched["调度器"] --> workers["抓取 worker（全局 + 每主机并发）"]
    workers --> safehttp["safehttp"]
    workers --> pipeline["解析 → 清洗 → 入库"] --> writer
  end
  safehttp -- "直连或命名代理" --> internet(("互联网"))
```

四条“唯一”原则：

1. 唯一出站入口：所有对外 HTTP 只能经 `safehttp`。
2. 唯一 HTML 管线：第三方 HTML 入库前统一用 ammonia 清洗。
3. 唯一密钥服务：GitHub Token、代理密码加密存储，绝不写入日志。
4. 公开面隔离：公开页面只读公开投影，不接触管理端数据。

### 一次抓取

```mermaid
flowchart TD
  due["订阅到期（自适应间隔 ± 抖动）"] --> req["条件请求（ETag / Last-Modified）"]
  req --> check{"URL 与解析出的 IP 合规？"}
  check -- 否 --> fail["失败，退避"]
  check -- 是 --> resp{"响应"}
  resp -- 304 --> next["安排下一次抓取"]
  resp -- 200 --> parse["解析（feed-rs，拒绝实体扩展）"] --> clean["清洗 HTML、生成摘要"] --> store["单事务写入文章"] --> next
  resp -- "3xx" --> hop["每一跳重新校验（≤ 3 跳）"] --> check
  resp -- "4xx / 5xx / 网络错误" --> fail
  fail --> next
```

抓取间隔按订阅的实际更新频率自适应（1 分钟到 24 小时），并遵守 `Retry-After`、`Cache-Control` 和 `Expires`。连续失败会指数退避，持续失败一周的订阅会自动暂停。完整设计见 [`docs/design.md`](docs/design.md)。

### 代理

```mermaid
flowchart LR
  feed["订阅"] --> mode{"网络设置"}
  mode -- "跟随默认设置" --> def{"设置了默认代理？"}
  def -- 否 --> direct["直连：解析并连接"]
  def -- 是 --> proxy
  mode -- "直连" --> direct
  mode -- "指定代理" --> proxy{"代理类型"}
  proxy -- "socks5" --> local["本地解析，把 IP 交给代理"]
  proxy -- "socks5h / http(s)" --> remote["由代理解析域名"]
  local & remote --> failclosed["代理不可用 → 抓取失败（绝不直连）"]
```

## 配置

环境变量（均以 `NANORSS_` 开头）：

| 变量 | 默认 | 说明 |
|---|---|---|
| `BASE_URL` | `http://localhost:8080` | 外部访问地址，用于 Origin 校验、公开 Feed 的绝对链接和 cookie 策略 |
| `LISTEN` | `0.0.0.0:8080` | 监听地址 |
| `DATA_DIR` | `/data` | 数据目录 |
| `KEK_FILE` | `/run/secrets/nanorss_kek` | 32 字节 KEK（原始字节或 base64） |
| `TRUSTED_PROXIES` | 空 | 可信反向代理的 CIDR，逗号分隔；只有来自这些地址的 `X-Forwarded-For` 才被采信 |
| `PASSWORD_HASH` | `standard` | 密码哈希强度（Argon2id）：`standard` 每次登录临时占用 7 MiB（OWASP 推荐的 m=7 MiB、t=5）；`strong` 占用 64 MiB，计算也更久。修改后在下次登录时生效 |
| `FETCH_CONCURRENCY` / `FETCH_PER_HOST` | `4` / `2` | 全局 / 单主机抓取并发 |
| `FETCH_TIMEOUT` | `20s` | 单次请求超时 |
| `FETCH_MAX_BODY` | `15MiB` | 解压后响应体上限 |
| `FETCH_ALLOW_PORTS` | 空 | 80/443 之外允许的目标端口 |
| `LOG` / `LOG_FORMAT` | `info` / `text` | 日志过滤与格式（`text` / `json`） |

其余设置（默认代理、轮询间隔、保留天数、快捷键、主题、语言）在网页的“设置 → 通用”中修改。“设置 → 隐私”中配置图片携带 Referer 的主机白名单（默认 `i.111666.best`）。

## 代理：搭配 warpsocks

[warpsocks](https://github.com/DejavuMoe/warpsocks) 把 Cloudflare WARP 暴露成 SOCKS5，首次启动会自动注册一个免费的 WARP 身份（不需要注册账号），适合给抓取换一个出口。

1. 在 `compose.yaml` 中启用 sidecar：
   - 取消 `warpsocks` 服务的注释，修改 `SOCKS_PASS`；
   - 取消 `nanorss` 下 `depends_on: [warpsocks]` 的注释。

   sidecar 不需要映射到宿主机端口，NanoRSS 通过 compose 网络访问它。
2. `docker compose up -d`。
3. 在 NanoRSS 的“设置 → 代理 → 添加代理”中：
   - 协议 `socks5h`，主机 `warpsocks`，端口 `1080`；
   - 填上相同的用户名和密码；
   - 然后点测试。
4. 在“设置 → 通用”中设为默认代理，或者只给个别订阅指定。

推荐 `socks5h`：域名由代理端（经 WARP）解析。WARP 出口访问不到你的内网，内网 Feed 请为该订阅选择“直连”。

## GitHub 仓库

在“设置 → GitHub”中输入 `owner/repo` 或仓库 URL，勾选 Releases / Commits / Tags。

- **不配置 Token**：只用 GitHub 公开的 Atom 地址（每个子源最近约 10 条），不消耗 API 额度。
- **配置 Token**：
  - 订阅时额外回填更早的 Releases（30 条）和 Commits（50 条）；
  - 每天同步仓库改名和默认分支变更；
  - 仓库变为私有时，自动从公开页面中移除。

Token 建议使用 fine-grained personal access token：Repository access 选 “Public repositories (read-only)”，不授予任何额外权限。Token 加密存储，只会发送给 `api.github.com`。

## NodeSeek

在「添加订阅」中选择 **NodeSeek**，再选择 **RSS**（`https://rss.nodeseek.com/`）或 **网页抓取**（`https://www.nodeseek.com/?sortBy=postTime`，按帖子发布时间排序）。网页抓取可选填写 Cookie 以查看权限帖；Cookie 加密存储，API 不会返回其内容。

## 公开页面

在“设置 → 公开页面”中：
1. 填写标题。
2. 选择要公开的订阅或文件夹（文件夹以后新增的订阅会自动包含）。
3. 打开“公开这个页面”并保存。

| 地址 | 内容 |
|---|---|
| `/p/<地址>` | 网页（零 JavaScript，分页） |
| `/p/<地址>/<时间>-<标识>` | 单篇文章（只显示标题时没有） |
| `/p/<地址>/feed.xml` | RSS 2.0 |
| `/p/<地址>/feed.atom` | Atom 1.0 |
| `/p/<地址>/feed.json` | JSON Feed 1.1 |
| `/p/<地址>/subscriptions.opml` | OPML（需单独开启，会公开订阅地址） |

默认设置：
- 随机地址（可自定义，或一键更换使旧链接失效）；
- 只显示摘要；
- 隐藏来源地址；
- `noindex`。

网页的界面文字按访客浏览器语言显示中文或英文。未发布或不存在的页面一律返回 404；每个 IP 每分钟限 120 次请求。

## 备份

“设置 → 通用 → 系统 → 立即备份”会在数据目录生成一致的 SQLite 快照。

备份时请同时保存 KEK（`nanorss_kek`；没有单独创建时是 `data/kek`），否则加密存储的 GitHub Token、代理密码无法解开。

## 开发

工具链统一由 [mise](https://mise.jdx.dev) 管理（`mise.toml`）。Rust 构建与测试在 Linux 中进行，以 GitHub Actions 的结果为准。

```bash
mise install          # 安装 rust / node / pnpm（Linux 上另含 zig、cargo-zigbuild）
mise run web-build    # 构建前端到 web/dist
mise run test         # Rust 测试
mise run lint         # rustfmt + clippy + svelte-check
mise run dev-server   # 后端 :8080
mise run dev-web      # 前端 Vite dev server（代理 /api 到 :8080）
mise run docker       # 构建镜像
```

### CI/CD

```mermaid
flowchart LR
  push["push / PR / tag"] --> web["web：类型检查 + 体积预算"]
  push --> lint["fmt · clippy"]
  push --> test["测试 · 规模预算"]
  push --> deny["cargo-deny"]
  push --> build["双架构构建（静态 musl，自带前端构建）"]
  build --> image["镜像：体积、冷启动、内存预算 + 加固冒烟测试"]
  web & lint & test & deny & image --> gate{"全部通过"}
  gate -- "master" --> edge["推送 :edge"]
  gate -- "tag vX.Y.Z" --> rel["推送 :vX.Y.Z + :latest"]
  gate -- "tag vX.Y.Z" --> ghrel["GitHub Release：二进制、校验和、中英文说明"]
```

另有独立的 workflow 在 PR、`master` 推送和每周定时运行 CodeQL 代码扫描。

技术栈：Rust（axum · rusqlite · reqwest · ammonia · feed-rs）+ Svelte 5 SPA（Vite · TypeScript）。参与开发前请阅读 [`CONTRIBUTING.md`](CONTRIBUTING.md)（流程、测试、发版）和 [`AGENTS.md`](AGENTS.md)，测试策略见 [`docs/testing.md`](docs/testing.md)。安全漏洞请按 [`SECURITY.md`](SECURITY.md) 私下报告。变更记录见 [`CHANGELOG.md`](CHANGELOG.md)。

## 许可证

[Apache-2.0](LICENSE)
