# 测试策略

本文说明 NanoRSS 的测试分层、各层的约定，以及“修过的 bug 都要留下测试”这条规则如何落实。贡献流程见
[`CONTRIBUTING.md`](../CONTRIBUTING.md)。

## 分层

| 层 | 位置 | 运行 | 作用 |
|---|---|---|---|
| 单元测试 | 各模块 `#[cfg(test)]`、`src/**/tests.rs` | `cargo test` | 纯函数：调度、解析、清洗、URL 策略 |
| 集成测试 | `src/fetch/tests.rs`、`src/safehttp/tests.rs`、`src/web/api_tests.rs` | `cargo test` | 进程内 HTTP / SOCKS5 假服务器 + 真 SQLite，覆盖抓取管线、代理、API |
| 性质测试 | 各测试模块中的 `proptest!` | `cargo test` | 对任意输入成立的不变量，见下文 |
| 规模测试 | `src/store/scale_tests.rs`（`#[ignore]`） | CI `scale` 作业：`cargo test --profile ci -- --ignored scale_`（release 优化、thin LTO） | 500 订阅 / 50 万条目下时间线 p95 < 50 ms |
| 镜像 | `.github/workflows/ci.yml` 的 `image` 作业 | CI | 镜像体积、加固容器冒烟 |
| 负载与内存 | `e2e/load/memory.ts`（`runs.ts` 连跑五次） | `mise run load`、CI `load` 作业 | 约一分钟的真实用法走完一遍，全程读 `/proc`，五次运行的中位数须满足 `docs/design.md` §1.3 的峰值内存与冷启动预算；流程与假站点见 `e2e/README.md` |
| 前端 | `web/` | `pnpm check`、CI `web` 作业 | 类型检查与包体预算 |
| 前端状态模型 | `web/src/lib/model/*.test.ts` | `pnpm test`（`node --test`，无额外依赖）、CI `web` 作业 | 列表 / 文章 / 全文 / 启动阶段 / 页面数据读取的状态迁移与竞态：过期响应不覆盖新状态、乐观更新失败回滚；订阅页的筛选、分组、选择修剪和编辑表单（保存、测试抓取、重新订阅各发送什么）；通用页表单与设置互转；未保存的设置在分区之间保留、回来时去掉已被删除的引用；公开页面表单的改动判断；代理表单保存时密码的三种发送方式 |
| 样式与静态约束 | `web/src/styles/tokens.test.ts`、`web/src/lib/i18n.test.ts` | `pnpm test`、CI `web` 作业 | 两段暗色调色板完全相同；`app.css` 不出现原始颜色、字重和层级字面值，也不引用未定义的令牌；公开页调色板与 `tokens.css` 保持一致；`web/index.html` 中所有 SVG 符号均有引用；`en.json` 与源码翻译键及占位符完整对应且无死键 |
| 架构约束（Rust） | `src/arch_tests.rs` | `cargo test` | 仓库自身的规则：出站 HTTP 只在 `safehttp`、只用 pnpm、Actions 与基础镜像按摘要固定、迁移编号连续并登记、两份 README 结构与链接一致；`clippy.toml` 与 `[lints.clippy]` 禁止生产代码 `unwrap`/`todo`/`dbg!`/`unimplemented` |
| 架构约束（前端） | `web/src/lib/model/purity.test.ts`、`web/src/lib/html.test.ts`、`web/src/styles/a11y.test.ts` | `pnpm test`、CI `web` 作业 | 状态模型不含 rune、DOM 与 `.svelte` 导入；`{@html}` 只渲染服务端已清洗的字段；忙碌状态只用 `aria-busy`、没有 `.busy` 类。每条规则的校验函数都有一个合成违规用例，证明它确实会拒绝 |
| 浏览器 | `e2e/tests/`（Playwright，独立的包与锁文件） | `mise run e2e`、CI `e2e` 作业（每个引擎一个作业） | 在 Chromium、Firefox、WebKit 上跑原先发版前人工核对的流程：初始化、添加订阅、键盘阅读、栏不随内容滚动、表单按钮一次点击即响应、文件夹排序与重命名（行高不变）、保存条、未保存的设置在分区之间保留、清除代理密码、手机宽度、退出与登录。每个测试一个全新实例，并行执行 |

## 性质测试

依赖 `proptest`（仅 dev-dependency，不进入二进制）。约定：

- 每条性质写成“对任意 X，Y 成立”的一句话注释；来源是某个已修复 bug 时，注释里写提交号。
- 输入生成器尽量贴近真实形态（合法 Atom、HTML 片段），再加一条“任意符号串”性质兜底防 panic。
- 失败时 proptest 会把最小反例写入 `proptest-regressions/`。**这些文件要提交**，它们会在每次运行时先被重放。
- 默认每条性质 256 个用例；耗时明显的性质用 `ProptestConfig::with_cases` 调低，CI 总时长优先。

### 已有的性质与来源

| 性质 | 位置 | 来源 |
|---|---|---|
| 含任意空白、注释、空 CDATA、自闭合文本元素的 Atom 文档都能解析，条目数与真实文本不变 | `src/feed/tests.rs` | `fa3182a` GitHub Tags 无法订阅 |
| 空元素清理保留全部真实文本且幂等 | `src/feed/tests.rs` | `da440d0` 清理逻辑重写 |
| 任意符号串输入下清理不 panic、不变长（线性时间另有用例） | `src/feed/tests.rs` | `da440d0` 二次方扫描 |
| 序言中任意位置、任意长度填充、任意大小写的内部 DTD 子集都被拒绝 | `src/feed/tests.rs` | 仅扫描前 64 KiB 的绕过 |
| 成功后的下次抓取在 [60 s, 24 h 或覆盖值] 内，自适应时不低于 5 分钟；失败退避在 [60 s, 24 h] 内 | `src/fetch/schedule.rs` | `da440d0` 抖动低于下限 |
| `redact` 输出不含 userinfo 密码与敏感查询值 | `src/safehttp/tests.rs` | 密钥不进日志 |
| 清洗后不残留 script、事件属性、`javascript:`、iframe / style / svg / form 等 | `src/feed/sanitize.rs` | 只渲染清洗后的 HTML |
| 任意文本去掉注释、script、style、内联 SVG 后不变长，不含 `<` 的文本原样保留 | `src/fetch/fulltext.rs` | 全文抽取的峰值内存 |
| 任意一个包含全部文件夹的顺序提交后，读回的顺序与提交的一致、位置为 0..n-1；缺少、未知或重复的 id 不改变任何位置 | `src/store/folders.rs` | 文件夹排序原为两次请求，中途失败会停在换了一半的状态 |

其他已修复问题用示例测试覆盖：同主机排队不占全局名额（`a_busy_host_never_holds_global_permits`）。

## 前端状态模型测试

`web/src/lib/model/` 下是不依赖 Svelte 与 DOM 的纯 TypeScript 状态模型（约定见该目录的 `README.md`），外部依赖
（API、计数器、设置）由调用方注入。测试用 Node 自带的 `node:test` 直接运行 `.ts`（Node 的类型擦除），不引入测试框架；
`tsconfig.test.json` 单独为测试文件提供 Node 类型，应用代码看不到它们。

- 用手动决定完成顺序的假 API（`testing.ts` 的 `deferred`）复现“后发先至”，测试名写用户会看到的现象。
- 修复前端竞态或状态错误时，先把迁移写进模型，再补一条在修复前失败的用例。
- 类型能挡住的错误用类型挡：测试里用 `// @ts-expect-error` 断言「这样写不能通过编译」（`pnpm check` 会对测试文件跑 `tsc`，
  断言失效时报错）。例：通用页的表单不是 `Settings`，不能再被转换一次（`settings.test.ts`）。

## 浏览器与负载测试

`e2e/` 是独立于 `web/` 的包（自己的 `package.json` 和锁文件），应用的依赖不受影响。两类测试都对真实的二进制运行，都在必需
检查 `ci-ok` 之内，CI 直接用 `build` 作业产出的 musl 二进制，不再单独编译：

- 浏览器测试：`fixtures.ts` 给每个测试起一个独立实例（空数据目录、空闲端口、经 API 建好账号并已登录），合成订阅由每个
  worker 一个的本机假站点（`lib/origin.ts`）提供。测试之间不共享状态，所以并行、可单独运行；失败时报告附带服务端日志，
  页面里出现未捕获的异常或服务端没有正常退出也算失败。三个引擎是三个并行作业。
- 负载与内存：`load/memory.ts` 起一个实例、一个假站点和一个本机 SOCKS5 代理，按上表的流程走一遍，逐阶段记录常驻内存、
  峰值和线程数，写进作业摘要；超出预算即失败。假站点的订阅覆盖 RSS / Atom / JSON Feed、gzip、ETag / 304、
  150 条的大订阅和约 1 MiB 的文章页（内联 JSON、SVG、大样式表），第二轮只有三分之一订阅有新文章。

读屏朗读和真机触屏仍然只能人工核对。本地运行见 `e2e/README.md`。

## 回归规则

1. 修 bug 先写一个在修复前失败的测试，能概括成不变量的写成性质测试。
2. `fix` 类 PR 若改动了 `src/`，CI 要求 diff 中新增至少一个 `#[test]`、`#[tokio::test]` 或 `proptest!`；
   确实无法测试时加 `no-regression-test` 标签并在 PR 中说明原因。
3. 测试名描述行为（`blank_text_constructs_never_reject_a_feed`），不描述实现。

## 不做什么

- 不为 async、SQLite、reqwest 相关的不变量做形式化证明（Kani 等）：成本远超收益，用性质测试和类型约束替代。
- 不在 CI 里跑依赖外网的测试；外部行为（GitHub、WARP）在部署后用端到端脚本验证。
