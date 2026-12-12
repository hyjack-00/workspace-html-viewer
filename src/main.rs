mod agent;
mod config;
mod dir_summary;
mod http;
mod ignore_rules;
mod index;
mod llm;
mod scanner;

use clap::Parser;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::info;

#[derive(Parser, Debug)]
#[command(
    name = "workspace-html-viewer",
    about = "High-performance read-only HTML navigator and static file server"
)]
struct Args {
    /// Directory to expose read-only
    #[arg(long, default_value = "/workspace")]
    root: PathBuf,

    /// Bind host (use 0.0.0.0 only behind a trusted network boundary)
    #[arg(long, default_value = "127.0.0.1")]
    host: String,

    /// Bind port
    #[arg(long, default_value_t = 8001)]
    port: u16,

    /// Seconds between background rescans
    #[arg(long, default_value_t = 60.0)]
    scan_interval: f64,

    /// Directory to store persisted config and snapshot cache (outside --root)
    #[arg(long)]
    state_dir: Option<PathBuf>,

    /// Number of parallel scanner threads (defaults to min(available_cpus * 2, 8))
    #[arg(long)]
    threads: Option<usize>,

    /// Run a single scan, print timing stats, and exit (for benchmarking)
    #[arg(long, default_value_t = false)]
    benchmark_scan: bool,

    /// Path to host DeepSeek Harness (`dsh`) binary; auto-detected from $DSH_BIN / $PATH if omitted
    #[arg(long)]
    dsh_bin: Option<PathBuf>,

    /// Unified AI assistant backend for Stage 1, Stage 2, and directory summaries: builtin | dsh
    #[arg(long, default_value = "builtin")]
    assistant_backend: String,

    /// Run interactive first-time API key authorization wizard for `builtin` mode and exit
    #[arg(long, default_value_t = false)]
    init_auth: bool,

    /// Explicitly authorize importing DEEPSEEK_API_KEY from ~/.dsh/.credentials.yaml or ~/.dsh/.env (non-interactive)
    #[arg(long, default_value_t = false)]
    import_dsh_key: bool,
}

fn default_state_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("workspace-html-viewer");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("workspace-html-viewer");
        }
    }
    PathBuf::from("/tmp/workspace-html-viewer")
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let threads = args.threads.unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(|n| (n.get() * 2).min(8))
            .unwrap_or(8)
    });

    if args.benchmark_scan {
        let canonical_root = std::fs::canonicalize(&args.root)?;
        let (matcher, _) = ignore_rules::IgnoreMatcher::from_root(&canonical_root);
        let matcher_arc = Arc::new(matcher);
        let full = scanner::scan_html_files(
            &canonical_root,
            Arc::clone(&matcher_arc),
            threads,
            scanner::ScanMode::Full,
            &std::collections::HashMap::new(),
        );
        println!(
            "benchmark_full: root={} files={} dirs_walked={} subtrees_cached={} threads={} duration_ms={}",
            canonical_root.display(),
            full.entries.len(),
            full.dirs_walked,
            full.subtrees_cached,
            threads,
            full.duration_ms
        );
        let incr = scanner::scan_html_files(
            &canonical_root,
            Arc::clone(&matcher_arc),
            threads,
            scanner::ScanMode::Incremental,
            &full.subtree_cache,
        );
        println!(
            "benchmark_incremental: root={} files={} dirs_walked={} subtrees_cached={} threads={} duration_ms={}",
            canonical_root.display(),
            incr.entries.len(),
            incr.dirs_walked,
            incr.subtrees_cached,
            threads,
            incr.duration_ms
        );
        return Ok(());
    }

    let state_dir = args.state_dir.unwrap_or_else(default_state_dir);

    if args.init_auth {
        let key = llm::resolve_or_authorize_api_key(&state_dir, args.import_dsh_key, true);
        if key.is_some() {
            println!("Auth ready for `builtin` backend.");
        } else {
            println!("No API key configured. You can also run with `--assistant-backend dsh`.");
        }
        return Ok(());
    }

    let mgr = index::IndexManager::new(
        args.root,
        state_dir.clone(),
        args.host.clone(),
        args.port,
        threads,
    );

    mgr.spawn_scanner_loop(args.scan_interval);

    let assistant_backend = llm::AssistantBackend::from_str_lossy(&args.assistant_backend);
    let dsh_bin = agent::resolve_dsh_bin(args.dsh_bin.as_deref());
    let llm_client = match assistant_backend {
        llm::AssistantBackend::Builtin => {
            llm::DeepSeekClient::for_builtin(&state_dir, args.import_dsh_key, true)
        }
        llm::AssistantBackend::Dsh => {
            llm::DeepSeekClient::for_dsh(mgr.root.clone(), &state_dir, dsh_bin.clone())
        }
    };
    let summaries = dir_summary::DirSummaryManager::new(
        mgr.root.clone(),
        state_dir.clone(),
        llm_client.clone(),
    );
    let agent = agent::AgentManager::new(
        mgr.root.clone(),
        state_dir,
        llm_client.clone(),
        Arc::clone(&summaries),
        dsh_bin,
        assistant_backend,
    );

    // Kick off async L1/L2 directory summary caching right away and keep it in sync on new dirs.
    {
        let mgr_bg = Arc::clone(&mgr);
        let sum_bg = Arc::clone(&summaries);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            let mut last_len = 0usize;
            loop {
                let files = mgr_bg.current_files();
                if !files.is_empty() && (last_len == 0 || files.len() != last_len) {
                    last_len = files.len();
                    sum_bg.trigger_background_sync(files, false);
                }
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        });
    }

    let app = http::build_router(http::AppState {
        index: Arc::clone(&mgr),
        summaries,
        agent: Arc::clone(&agent),
    });
    let addr: SocketAddr = format!("{}:{}", args.host, args.port).parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!(
        "serving http://{}/ root={} scan_interval={}s threads={} assistant_backend={} ai_enabled={} model={} dsh_bin={}",
        addr,
        mgr.root.display(),
        args.scan_interval,
        threads,
        agent.backend().as_str(),
        agent.is_configured(),
        agent.model_name(),
        agent.dsh_bin_display(),
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        let mut sig = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler");
        sig.recv().await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("shutting down");
}
