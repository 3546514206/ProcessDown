# desktop

桌面版本（Rust + Tauri）预留目录，尚未开始实现。

- 目标形态：Windows 单 exe / macOS .app，免安装、免 Node 运行时。
- 技术方向：Rust 后端 + 内嵌 WebView（Tauri v2），前端沿用 `web/public/` 的页面与接口契约；详细方案待定稿。
- 在此之前，请勿把 Web 版本代码或运行时数据放进本目录。
