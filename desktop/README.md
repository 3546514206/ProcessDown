# desktop

ProcessDown 桌面版：Rust 重写的后端 + 内嵌 Web 前端（`../web/public`、`../web/prompts`、`../web/assets` 通过 `rust-embed` 编译进二进制）。前端代码零改动复用，由本地 HTTP 服务提供页面与全部 `/api` 契约；桌面壳是 Tauri v2 原生窗口，启动后直接打开应用窗口（系统 WebView），不经过系统浏览器。

## 形态

- 单个可执行文件 `processdown`，无 Node 运行时依赖；Rust 依赖中 PNG 导出用纯 Rust 的 `resvg` + `tiny-skia`（无原生扩展）。
- 窗口用 Tauri v2（系统 WebView：macOS WKWebView / Windows WebView2 / Linux WebKitGTK）承载 `http://127.0.0.1:<port>`，与接口契约、前端代码完全一致；服务跑在 Tauri 的 tokio 运行时里，关闭窗口进程即退出。
- 可用 `scripts/bundle-macos.sh` 打成 macOS `.app`，Finder 双击启动；启动脚本把 cwd 切回仓库 `desktop/`，因此 `.app` 依赖仓库位置（移动后找不到 `.env` 与 `run/`）。
- 用户数据、会话、日志与配置沿用 `run/users/`、`run/session/`、`run/processdown.log`、`.env`、`config/config.json` 的约定，均相对于进程**当前工作目录**（请在 `desktop/` 下启动）。
- LLM 配置可在右上角"设置"里填写，保存到 `~/.processdown/settings.json`（目录不存在时自动创建，隐藏目录 0700、文件 0600），保存后立即生效、无需重启。优先级：用户设置 > 项目 `.env` > 环境变量；某项保存为空会清除该覆盖、回落到下一级。Windows 下以 `USERPROFILE` 定位家目录。
- LLM 三件套（`LLM_API_BASE_URL` / `LLM_API_KEY` / `LLM_MODEL`）不完整时**不再退出**：窗口照常打开、登录与会话可用，生成请求返回"LLM 服务未配置"的明确提示（`.env` 补齐后重启即可）。端口被占用等启动期致命错误在 Finder 双击场景下会弹系统对话框，不再静默退出。

## 构建与运行

要求 Rust stable（2021 edition）。

```bash
cd desktop
cp .env.example .env              # 填入 LLM_API_BASE_URL / LLM_API_KEY / LLM_MODEL

cargo build                        # 或 cargo build --release
cargo test                         # 单元测试（extractor / llm / welcome / export）
cargo run                          # 启动桌面窗口（Tauri 原生窗口，不开系统浏览器）
LLM_API_BASE_URL=... LLM_API_KEY=... LLM_MODEL=... cargo run
cargo run -- --no-open             # 只起本地 HTTP 服务、不开窗口（冒烟脚本/远程调试）

# macOS 应用包：先生成 release 二进制，再封成 .app
cargo build --release && bash scripts/bundle-macos.sh   # 产物 dist/ProcessDown.app
```

`--no-open`（别名 `--no-window`）跳过窗口创建，保留 Ctrl-C / SIGTERM 优雅退出；端口被占用时会在开窗口前报错退出。`scripts/bundle-macos.sh` 支持 `PROFILE=debug` 复用调试构建。

## LLM 设置

登录后右上角齿轮按钮打开设置弹层，填写 `LLM_API_BASE_URL` / `LLM_API_KEY` / `LLM_MODEL`，保存即写 `~/.processdown/settings.json` 并热更新：

- 优先级：**用户设置 > 项目 `.env` > 环境变量**。每项独立回退：某项留空保存（或从文件里删键）即清除该字段的用户覆盖，回落到 `.env` / 环境变量的值。
- 文件格式 `{"llm": {"base_url": "...", "api_key": "...", "model": "..."}}`，其余顶层键原样保留；写入走 tmp + rename，权限 0600。
- 接口：`GET /api/settings/llm` 返回 `{llm, user, sources}`（`sources` 为 `user` / `env_file` / `env` / `none`）；`POST|PATCH /api/settings/llm` 保存，body 里缺省的字段保持不变、空串清除该字段。两条都受 Bearer 登录保护。
- 桌面壳与 Web 版接口一致；`desktop/src/config.rs` 在启动时按同一优先级求值，`GeneratorService` 持有可热更新的 `LlmService`。

## 测试

```bash
cargo test                   # 11 项单元测试：extractor / llm / welcome / export
bash scripts/smoke.sh        # 端到端 HTTP 冒烟：自带 stub LLM（scripts/stub-llm.py），不调真实模型
```

`scripts/smoke.sh` 会在 3457 起 stub LLM、3456 起 desktop 服务，依次验证静态资源与缓存头、非法请求边界、注册/登录、会话与 diagram 恢复、非流式生成、会话列表、重生成、流式 SSE、PNG 导出，结束后自动清理进程。运行产生的 `run/` 可手动删除。

手动联调：把 `.env` 里的 `LLM_API_BASE_URL` 指向 `http://127.0.0.1:3457/v1`，先 `python3 scripts/stub-llm.py` 再启动服务，即可在不消耗真实额度的情况下看完整前端流程。

## 模块

| 文件 | 对应 Web 版 | 说明 |
| --- | --- | --- |
| `src/main.rs` | `src/server/index.js` 启动段 | 解析参数、初始化日志、清理旧会话、同步绑定端口、启动本地服务 + Tauri 原生窗口（`--no-open` 为无窗口模式）、优雅退出 |
| `src/server.rs` | `src/server/index.js` + 中间件 + `routes/api.js` | axum `fallback` 手动复刻中间件链（cors → rateLimit → 静态/API → X-API-Key → validator → parseBody → authUser → dispatch）与全部路由契约 |
| `src/config.rs` | `src/config/loader.js` | 用户设置 > `.env` > 环境变量 > `config/config.json` > 默认值；`~/.processdown/settings.json` 读写；`LLM_API_KEY`/`API_AUTH_KEY` 只走用户设置、环境变量或 `.env`，不写 `config.json` |
| `src/llm.rs` | `src/services/llm/index.js` | OpenAI 兼容 `/chat/completions`，流式 SSE、`<think>` 跨 chunk 拆分、reasoning_content 直通、AbortSignal、TCP 探活 |
| `src/generator.rs` | `src/services/generator.js` | 生成/重生成/流式生成编排：extract → autoFix → validate，系统提示词内嵌自 `../web/prompts/system.txt` |
| `src/extractor.rs` | `src/services/extractor.js` | 剥离 `<think>`、全角标点、emoji、Tab、`opt`+`else` 改写、erDiagram 引号、gitGraph v10 语法修复等 |
| `src/user_store.rs` | `src/services/userStore.js` | scrypt 密码、256bit token、`timingSafeEqual` 等价比较、登录轮换、防枚举、会话摘要列表；`run/users/` 永不自动清理 |
| `src/session_store.rs` | `src/services/sessionStore.js` | `history.json` + `diagram.json` 覆盖层（tmp+rename 原子写、损坏备份）、UUID 校验、只清理 `run/session/` |
| `src/export.rs` | `src/services/export.js` + `src/utils/svgForeignObjectToText.js` | SVG→PNG（resvg + tiny-skia），foreignObject 扁平化为 `<text>/<tspan>`，内嵌思源黑体，字体归一化 |
| `src/welcome.rs` | 欢迎页示例加载 | 白名单 key → `web/prompts/welcome/*.md` 的 fenced mermaid 代码 |
| `src/logger.rs` | `src/utils/logger.js` | 同步写 `run/processdown.log`，仅在 stdout 为 TTY 时镜像；密钥脱敏 |

`tauri.conf.json` / `build.rs` / `icons/`：Tauri v2 配置（窗口在运行期由 `src/main.rs` 创建并指向本地端口，`app.windows` 留空）、打包脚本、应用图标（`icon.png` 供窗口/上下文，`icon.icns` 供 `.app`）。

## 与 Web 版的已知差异

- 缺少 LLM 配置时仍启动窗口（Web 版直接退出）：桌面版从 Finder 启动看不到终端报错，静默退出会被当成"点了没反应"；改为在生成时报错。
- 静态资源来自编译期内嵌（`rust-embed`），改 `web/public` 需重新 `cargo build`；不提供运行时热更新。
- PNG 导出中 `LoadSystemFonts` 等价物关闭，仅加载内嵌的思源黑体（与 Web 版行为一致：`loadSystemFonts: false`）。
- 无 `bin/start.sh` 的 `git pull` 自动同步与守护进程封装；桌面场景直接运行二进制。
- 未实现 `NODE_ENV=production` 下的进程守护/日志轮转（日志为单文件追加）。
