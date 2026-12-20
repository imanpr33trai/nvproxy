//! nvproxy binary entry point.

use std::net::SocketAddr;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use nvproxy::app::build_router;
use nvproxy::cli::{self, Cli};
use nvproxy::config;
use nvproxy::shutdown::Shutdown;
use nvproxy::state::AppState;

#[tokio::main]
async fn main() {
    // Load .env if present (development convenience).
    let _ = dotenvy::dotenv();

    let args = Cli::parse();
    let Cli {
        config: toml_path,
        json_config: json_path,
        print_config,
        command,
    } = args;

    // Management subcommands (config/provider/model/init) run synchronously and
    // exit without starting the server.
    if let Some(cmd) = command {
        let cli = Cli {
            config: toml_path.clone(),
            json_config: json_path.clone(),
            print_config: false,
            command: None,
        };
        let code = cli::run_with_command(cmd, &cli).await;
        std::process::exit(code);
    }

    // Server mode: load configuration with the full precedence chain
    // (TOML + env, then persistent JSON, then env re-applied).
    let cfg = match config::load_with_json(toml_path.as_deref(), json_path.as_deref()) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("configuration error: {e}");
            std::process::exit(1);
        }
    };

    // Initialize logging.
    init_logging(&cfg);

    // Surface where the API keys came from. A silent environment override of a
    // stored key is a common source of confusing auth failures, so make the
    // effective source explicit (never the key value itself).
    if cfg.auth.enabled {
        tracing::info!(
            proxy_api_key_source = cfg.auth.key_source.label(),
            "proxy API key source"
        );
    }
    if cfg.provider.nvidia.configured {
        tracing::info!(
            nvidia_api_key_source = cfg.provider.nvidia.key_source.label(),
            "NVIDIA API key source"
        );
    }

    if print_config {
        print_config_summary(&cfg);
        return;
    }

    // Build shared state.
    let state = match AppState::new(cfg.clone()) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "failed to initialize application state");
            std::process::exit(1);
        }
    };

    // Build the router.
    let router = build_router(state.clone());

    // Bind the listener.
    let addr: SocketAddr = match format!("{}:{}", cfg.server.host, cfg.server.port).parse() {
        Ok(a) => a,
        Err(e) => {
            tracing::error!(error = %e, "failed to parse bind address");
            std::process::exit(1);
        }
    };

    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            tracing::error!(error = %e, "failed to bind listener");
            std::process::exit(1);
        }
    };

    tracing::info!(
        %addr,
        max_concurrent = cfg.server.max_concurrent_requests,
        auth_enabled = cfg.auth.enabled,
        "nvproxy listening"
    );

    // Graceful shutdown.
    let shutdown = Shutdown::new();
    let shutdown_for_signal = shutdown.clone();
    tokio::spawn(async move {
        wait_for_signal().await;
        tracing::info!("shutdown signal received");
        shutdown_for_signal.trigger();
    });

    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            shutdown.wait().await;
        })
        .await
        .expect("server error");

    tracing::info!("nvproxy shut down");
}

/// Initialize tracing/logging from the configuration.
fn init_logging(cfg: &config::Config) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::try_new(&cfg.logging.level).unwrap_or_else(|_| EnvFilter::new("info"))
    });

    match cfg.logging.format.as_str() {
        "json" => {
            tracing_subscriber::fmt()
                .json()
                .with_env_filter(filter)
                .init();
        }
        _ => {
            tracing_subscriber::fmt().with_env_filter(filter).init();
        }
    }
}

/// Print a configuration summary without revealing secrets.
fn print_config_summary(cfg: &config::Config) {
    println!("nvproxy configuration:");
    println!(
        "  source: {}",
        cfg.source.as_deref().unwrap_or("(defaults + env)")
    );
    println!("  host: {}", cfg.server.host);
    println!("  port: {}", cfg.server.port);
    println!(
        "  max_concurrent_requests: {}",
        cfg.server.max_concurrent_requests
    );
    println!(
        "  max_request_body_bytes: {}",
        cfg.server.max_request_body_bytes
    );
    println!("  provider: nvidia");
    println!("  base_url: {}", cfg.provider.nvidia.base_url);
    println!("  api_key_configured: {}", cfg.provider.nvidia.configured);
    println!(
        "  nvidia_api_key_source: {}",
        cfg.provider.nvidia.key_source.label()
    );
    println!("  auth_enabled: {}", cfg.auth.enabled);
    println!(
        "  proxy_api_key_configured: {}",
        cfg.proxy_api_key().is_some()
    );
    println!("  proxy_api_key_source: {}", cfg.auth.key_source.label());
    println!("  retry_enabled: {}", cfg.retry.enabled);
    println!(
        "  default_model: {}",
        cfg.models.default_model.as_deref().unwrap_or("(none)")
    );
    println!("  model_aliases: {}", cfg.models.aliases.len());
    println!("  log_level: {}", cfg.logging.level);
    println!("  log_format: {}", cfg.logging.format);
}

/// Wait for a termination signal (SIGTERM or SIGINT).
async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to register SIGTERM handler");
        let mut sigint =
            signal(SignalKind::interrupt()).expect("failed to register SIGINT handler");
        tokio::select! {
            _ = sigterm.recv() => {}
            _ = sigint.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
