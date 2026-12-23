//! ProcessDown 桌面版入口：启动内嵌前端的本地 HTTP 服务，并用 Tauri 原生窗口承载界面。
//!
//! 界面仍是同一套 HTTP 服务（前端 `web/public` 与 `/api/*` 契约不变），
//! 桌面壳只负责开一个指向 `http://127.0.0.1:<port>` 的 WebView 窗口，不经过系统浏览器。
//! `--no-open`（别名 `--no-window`）保留无窗口的纯服务模式，供冒烟脚本与调试使用。

mod config;
mod export;
mod extractor;
mod generator;
mod llm;
mod logger;
mod server;
mod session_store;
mod user_store;
mod welcome;

use std::net::SocketAddr;
use tokio::net::TcpListener;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let headless = args
        .iter()
        .any(|a| a == "--no-open" || a == "--no-window");

    let config = config::load_config();
    logger::init(&config.logging.level);
    session_store::cleanup_expired_sessions(&config);

    let missing_llm: Vec<&str> = ["LLM_API_BASE_URL", "LLM_API_KEY", "LLM_MODEL"]
        .into_iter()
        .filter(|k| std::env::var(k).map(|v| v.is_empty()).unwrap_or(true))
        .collect();
    if !missing_llm.is_empty() {
        let note = format!(
            "LLM 配置不完整（缺少 {}）：应用会打开，但生成功能不可用，请在 desktop/.env 补齐后重启",
            missing_llm.join("、")
        );
        logger::warn(&note);
        eprintln!("Warning: {}", note);
    }

    // 先同步绑定端口：端口被占用时在开窗口之前就给出明确错误，而不是打开一个空白窗口。
    let bind_addr = format!("{}:{}", config.server.host, config.server.port);
    let std_listener = match std::net::TcpListener::bind(&bind_addr) {
        Ok(l) => l,
        Err(e) => fatal(&format!("Failed to bind {}: {}", bind_addr, e)),
    };
    if let Err(e) = std_listener.set_nonblocking(true) {
        fatal(&format!("Failed to configure listener: {}", e));
    }

    let display_host = if config.server.host == "0.0.0.0" {
        "127.0.0.1"
    } else {
        config.server.host.as_str()
    };
    let url = format!("http://{}:{}", display_host, config.server.port);

    logger::info(&format!(
        "ProcessDown server running on http://{}:{}",
        config.server.host, config.server.port
    ));
    logger::info(&format!(
        "   Environment: {}",
        if config.production { "production" } else { "development" }
    ));
    logger::info(&format!("   Auth enabled: {}", config.auth.enabled));
    logger::info(&format!(
        "   CORS origins: {}",
        if config.cors.origins.is_empty() {
            "none".to_string()
        } else {
            config.cors.origins.join(", ")
        }
    ));
    println!("ProcessDown 已启动：{}", url);

    let state = server::AppState::new(config);
    let router = server::build_router(state);

    if headless {
        run_headless(std_listener, router);
    } else {
        run_desktop(std_listener, router, url);
    }
}

/// 无窗口模式：纯 HTTP 服务，Ctrl-C / SIGTERM 优雅退出（冒烟脚本与远程调试用）。
fn run_headless(std_listener: std::net::TcpListener, router: axum::Router) {
    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => fatal(&format!("Failed to start tokio runtime: {}", e)),
    };
    rt.block_on(async move {
        let listener = match TcpListener::from_std(std_listener) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("Failed to start listener: {}", e);
                return;
            }
        };
        let shutdown = async {
            let ctrl_c = async {
                let _ = tokio::signal::ctrl_c().await;
            };
            #[cfg(unix)]
            let terminate = async {
                if let Ok(mut sig) =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                {
                    sig.recv().await;
                }
            };
            #[cfg(not(unix))]
            let terminate = std::future::pending::<()>();
            tokio::select! {
                _ = ctrl_c => {},
                _ = terminate => {},
            }
            logger::info("Shutting down gracefully...");
        };
        let serve = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown);
        if let Err(e) = serve.await {
            logger::error(&format!("Server error: {}", e));
        }
        logger::info("Server closed");
    });
}

/// 桌面模式：本地服务跑在 Tauri 的异步运行时里，主线程进入原生事件循环并创建 WebView 窗口。
fn run_desktop(std_listener: std::net::TcpListener, router: axum::Router, url: String) {
    let app_url = match url.parse::<tauri::Url>() {
        Ok(u) => u,
        Err(e) => fatal(&format!("Invalid app url {}: {}", url, e)),
    };
    let result = tauri::Builder::default()
        .setup(move |app| {
            tauri::async_runtime::spawn(async move {
                match TcpListener::from_std(std_listener) {
                    Ok(listener) => {
                        let serve = axum::serve(
                            listener,
                            router.into_make_service_with_connect_info::<SocketAddr>(),
                        );
                        if let Err(e) = serve.await {
                            logger::error(&format!("Server error: {}", e));
                        }
                        logger::info("Server closed");
                    }
                    Err(e) => {
                        logger::error(&format!("Failed to start listener: {}", e));
                    }
                }
            });

            let window = tauri::WebviewWindowBuilder::new(
                app,
                "main",
                tauri::WebviewUrl::External(app_url),
            )
            .title("ProcessDown")
            .inner_size(1360.0, 880.0)
            .min_inner_size(960.0, 640.0)
            .build()?;
            let _ = window.set_focus();
            Ok(())
        })
        .run(tauri::generate_context!());
    if let Err(e) = result {
        logger::error(&format!("Desktop app error: {}", e));
        fatal(&format!("启动桌面应用失败：{}", e));
    }
}

/// 启动期致命错误：终端里输出 stderr；Finder 双击时 stderr 无处可看，macOS 上额外弹系统对话框。
fn fatal(message: &str) -> ! {
    eprintln!("{}", message);
    #[cfg(target_os = "macos")]
    {
        use std::io::IsTerminal;
        if !std::io::stderr().is_terminal() {
            let escaped = message
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', " ");
            let script = format!(
                "display alert \"ProcessDown 启动失败\" message \"{}\" as critical",
                escaped
            );
            let _ = std::process::Command::new("osascript")
                .arg("-e")
                .arg(script)
                .status();
        }
    }
    std::process::exit(1);
}
