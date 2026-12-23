# AGENTS.md

本仓库分两条线，按目录隔离：

- `web/`：现有 Node.js Web 版本，全部代码、测试、文档都在 `web/` 下。开发前先读 `web/AGENTS.md`（架构、约定与坑的详细说明）。
- `desktop/`：Rust 重写版本，后端（axum + reqwest + resvg）与内嵌前端（`rust-embed` 编译进 `web/public`、`web/prompts`、`web/assets`），桌面壳为 Tauri v2 原生窗口（系统 WebView 加载本地 `http://127.0.0.1:<port>`，不经过系统浏览器），接口契约与 Web 版一致。说明见 `desktop/README.md`。

## 常用命令

所有 Web 相关命令都在 `web/` 下执行（服务用 `process.cwd()` 定位 `public/`、`prompts/`、`run/`、`.env`，不能在仓库根目录启动）：

```bash
cd web
npm test                 # node:test 单元测试
node src/server/index.js # 前台启动
./bin/start.sh start     # 后台运行：start | stop | restart | status
```

desktop 相关命令在 `desktop/` 下执行（同样用 `current_dir()` 定位 `run/`、`.env`、`config/`）：

```bash
cd desktop
cargo test               # 单元测试
cargo run                # 前台启动桌面窗口（Tauri 原生窗口）
cargo run -- --no-open   # 只起本地服务、不开窗口
cargo build --release    # 发布构建
bash scripts/bundle-macos.sh   # macOS .app → dist/ProcessDown.app（先 release 构建）
```

## 约定

- 两个目录各自独立，不共享运行时依赖；`web/`、`desktop/` 各自的 `.env`、`run/` 均为本地数据，不入库（`desktop/target/` 也不入库）。
- `web/run/users/`、`desktop/run/users/` 下的用户账号与历史会话永久保留，任何清理逻辑不得触碰。
- LLM 三件套（`LLM_API_BASE_URL` / `LLM_API_KEY` / `LLM_MODEL`）的生效优先级：右上角"设置"保存的用户设置（`~/.processdown/settings.json`，隐藏目录 0700）> 项目 `.env` > 进程环境变量。Web 与 desktop 必须保持一致；某项为空表示清除覆盖、回落下一级。保存后热更新 LLM 配置，无需重启。
- `desktop/` 的前端资源在编译期从 `web/` 内嵌：改 `web/public`、`web/prompts`、`web/assets` 后需重新 `cargo build`。
- 改动 `web/` 前请阅读 `web/AGENTS.md` 中对应的模块说明与「约定与坑」；改动 `desktop/` 前请对照 Web 版实现，保持接口与行为一致。
