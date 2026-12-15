//! Server runtime: tracing, configuration loading, serving with graceful shutdown.

use std::{future::Future, sync::Arc, time::Duration};

use anyhow::Context;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::info;
use tracing_subscriber::{EnvFilter, fmt, prelude::*};
use vmware_exporter_infrastructure::{
    config::Config,
    connections::{Connections, IDLE_TTL},
};

use crate::{
    app::{AppState, CachedScraper, VsphereScraper, router},
    cli::Args,
};

/// Installs the global subscriber. `RUST_LOG` wins over `-l`.
pub fn init_tracing(args: &Args) {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(args.log_directive()));
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(fmt::layer().with_target(false))
        .try_init();
}

pub fn load_config(
    args: &Args,
    env: impl IntoIterator<Item = (String, String)>,
) -> anyhow::Result<Config> {
    match &args.config {
        None => Ok(Config::from_env(env)?),
        Some(path) => {
            let yaml = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            Ok(if args.merge_env {
                Config::from_yaml_and_env(&yaml, env)?
            } else {
                Config::from_yaml(&yaml)?
            })
        }
    }
}

/// Serves until `shutdown` completes, then drains requests.
pub async fn serve(
    listener: TcpListener,
    state: AppState,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}

/// Resolves on Ctrl-C or SIGTERM.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { () = ctrl_c => {}, () = terminate => {} }
}

/// Runs the exporter until a shutdown signal arrives.
pub async fn run(args: Args) -> anyhow::Result<()> {
    init_tracing(&args);
    let config = load_config(&args, std::env::vars())?;
    let addr = args.bind_addr().context("invalid --address")?;
    let connections = Arc::new(Connections::new());
    let scraper = CachedScraper::new(Arc::new(VsphereScraper::new(Arc::clone(&connections))));
    let state = AppState::new(config, Arc::new(scraper), args.fixed_metric_names);

    let stop = CancellationToken::new();
    let janitor = {
        let (connections, stop) = (Arc::clone(&connections), stop.clone());
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            loop {
                tokio::select! {
                    () = stop.cancelled() => break,
                    _ = tick.tick() => { connections.evict_idle(IDLE_TTL).await; }
                }
            }
        })
    };

    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    info!(%addr, version = env!("CARGO_PKG_VERSION"), "starting web server");
    serve(listener, state, shutdown_signal()).await?;

    info!("shutting down");
    stop.cancel();
    let _ = janitor.await;
    connections.close_all().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn args(extra: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("vmware_exporter").chain(extra.iter().copied()))
            .unwrap()
    }

    fn write_config(name: &str, yaml: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("vmware_exporter_{name}_{}.yml", std::process::id()));
        std::fs::write(&path, yaml).unwrap();
        path
    }

    #[test]
    fn without_a_file_the_environment_is_used() {
        let c = load_config(&args(&[]), env(&[("VSPHERE_HOST", "vc")])).unwrap();
        assert_eq!(c.section("default").1.vsphere_host.as_deref(), Some("vc"));
    }

    #[test]
    fn with_a_file_the_environment_is_ignored_unless_merging() {
        let path = write_config("file", "default:\n  vsphere_host: from-file\n");
        let p = path.to_str().unwrap();
        let plain = load_config(&args(&["-c", p]), env(&[("VSPHERE_HOST", "from-env")])).unwrap();
        assert_eq!(
            plain.section("default").1.vsphere_host.as_deref(),
            Some("from-file")
        );
        let merged = load_config(
            &args(&["-c", p, "--merge-env"]),
            env(&[("VSPHERE_HOST", "from-env")]),
        )
        .unwrap();
        assert_eq!(
            merged.section("default").1.vsphere_host.as_deref(),
            Some("from-env")
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn missing_or_invalid_files_are_errors_with_context() {
        let err = load_config(&args(&["-c", "/nonexistent/x.yml"]), env(&[])).unwrap_err();
        assert!(
            format!("{err:#}").contains("reading /nonexistent/x.yml"),
            "{err:#}"
        );
        let path = write_config("nodefault", "esx: {}\n");
        let err = load_config(&args(&["-c", path.to_str().unwrap()]), env(&[])).unwrap_err();
        assert!(err.to_string().contains("default"), "{err}");
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn serve_stops_when_the_shutdown_future_completes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let state = AppState::new(
            Config::from_env(env(&[])).unwrap(),
            Arc::new(VsphereScraper::new(Arc::new(Connections::new()))),
            false,
        );
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(serve(listener, state, async move {
            let _ = rx.await;
        }));
        tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[test]
    fn tracing_init_is_idempotent() {
        init_tracing(&args(&["-l", "debug"]));
        init_tracing(&args(&[]));
    }
}
