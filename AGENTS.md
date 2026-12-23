# AGENTS.md

本仓库分两条线，按目录隔离：

- `web/`：现有 Node.js Web 版本，全部代码、测试、文档都在 `web/` 下。开发前先读 `web/AGENTS.md`（架构、约定与坑的详细说明）。
- `desktop/`：桌面版本（Rust + Tauri）预留目录，目前尚未开始实现。

## 常用命令

所有 Web 相关命令都在 `web/` 下执行（服务用 `process.cwd()` 定位 `public/`、`prompts/`、`run/`、`.env`，不能在仓库根目录启动）：

```bash
cd web
npm test                 # node:test 单元测试
node src/server/index.js # 前台启动
./bin/start.sh start     # 后台运行：start | stop | restart | status
```

## 约定

- 两个目录各自独立，不共享运行时依赖；`web/` 的 `.env`、`run/`、`node_modules/` 均为 `web/` 内本地数据，不入库。
- `web/run/users/` 下的用户账号与历史会话永久保留，任何清理逻辑不得触碰。
- 改动 `web/` 前请阅读 `web/AGENTS.md` 中对应的模块说明与「约定与坑」。
