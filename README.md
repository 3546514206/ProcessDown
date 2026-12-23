# ProcessDown

AI 驱动的自然语言流程图生成工具，将描述转换为 Mermaid 图表。

## 目录

```
ProcessDown/
├── web/        # Web 版本（Node.js 实现，当前线上形态）
├── desktop/    # 桌面版本（Rust/Tauri，规划中）
└── README.md
```

- Web 版本的使用、配置、API 与架构说明见 [web/README.md](web/README.md)。
- 开发约定见 [web/AGENTS.md](web/AGENTS.md)。

## 快速开始（Web）

```bash
cd web
cp .env.example .env   # 填入 LLM_API_BASE_URL / LLM_API_KEY / LLM_MODEL
npm install
./bin/start.sh start
```

服务默认监听 `http://localhost:3000`。
