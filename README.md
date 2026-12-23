# ProcessDown

AI 驱动的自然语言流程图生成工具，将描述转换为 Mermaid 图表。

## 目录

```
ProcessDown/
├── web/        # Web 版本（Node.js 实现，当前线上形态）
├── desktop/    # 桌面版本（Rust 重写，内嵌同一套前端）
└── README.md
```

- Web 版本的使用、配置、API 与架构说明见 [web/README.md](web/README.md)。
- 桌面版本的使用说明见 [desktop/README.md](desktop/README.md)。
- 开发约定见根目录 `AGENTS.md` 与 [web/AGENTS.md](web/AGENTS.md)。

## 快速开始（Web）

```bash
cd web
cp .env.example .env   # 填入 LLM_API_BASE_URL / LLM_API_KEY / LLM_MODEL
npm install
./bin/start.sh start
```

服务默认监听 `http://localhost:3000`。

## 快速开始（Desktop）

```bash
cd desktop
cp .env.example .env   # 填入 LLM_API_BASE_URL / LLM_API_KEY / LLM_MODEL
cargo run --release           # 启动桌面窗口（Tauri 原生窗口，不开系统浏览器）
```

服务默认监听 `http://127.0.0.1:3000`；前端资源、系统提示词与字体已编译进二进制。macOS 可再运行 `bash scripts/bundle-macos.sh` 打包成 `dist/ProcessDown.app` 双击启动；`--no-open` 只起服务不开窗口。
