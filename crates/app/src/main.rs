//! Remote Manager entry point: paths, logging, storage, credential store,
//! Tokio runtime and GPUI application.

// Release builds on Windows are GUI applications: no console window opens
// next to the main window. Diagnostics go to the log files.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use application::{AppConfig, AppPaths, Services, UiPrefs};
use credentials::{CredentialStore, KeyringStore};
use storage::Store;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::writer::MakeWriterExt;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Environment variable overriding the log filter (e.g. `debug`).
const LOG_ENV: &str = "REMOTE_MANAGER_LOG";

struct Dirs {
    config: PathBuf,
    data: PathBuf,
    logs: PathBuf,
    freerdp: PathBuf,
    downloads: PathBuf,
}

fn dirs() -> Result<Dirs> {
    let project = directories::ProjectDirs::from("com", "PearlSolutions", "RemoteManager")
        .context("cannot determine the user directories (no home directory?)")?;
    let data = project.data_local_dir().to_path_buf();
    let downloads = directories::UserDirs::new()
        .and_then(|u| u.download_dir().map(Path::to_path_buf))
        .unwrap_or_else(|| data.join("downloads"));
    Ok(Dirs {
        config: project.config_dir().to_path_buf(),
        logs: data.join("logs"),
        freerdp: data.join("freerdp"),
        data,
        downloads,
    })
}

/// Creates a private directory (mode 700 on Unix).
fn private_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path).with_context(|| format!("cannot create {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("cannot restrict permissions of {}", path.display()))?;
    }
    Ok(())
}

fn init_logging(dirs: &Dirs, config: &AppConfig) -> Result<tracing_appender::non_blocking::WorkerGuard> {
    let appender = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("remote-manager")
        .filename_suffix("log")
        .max_log_files(config.logging.max_files)
        .build(&dirs.logs)
        .context("cannot open the log directory")?;
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let filter = std::env::var(LOG_ENV)
        .ok()
        .and_then(|v| EnvFilter::try_new(v).ok())
        .or_else(|| EnvFilter::try_new(&config.logging.level).ok())
        .unwrap_or_else(|| EnvFilter::new("info"));
    tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(writer.and(std::io::stderr.with_max_level(tracing::Level::WARN))),
        )
        .try_init()
        .context("cannot initialize logging")?;
    Ok(guard)
}

fn main() -> Result<()> {
    let dirs = dirs()?;
    for dir in [&dirs.config, &dirs.data, &dirs.logs, &dirs.freerdp] {
        private_dir(dir)?;
    }

    let config_path = dirs.config.join("config.toml");
    let (config, config_error) = match AppConfig::load(&config_path) {
        Ok(config) => (config, None),
        Err(err) => (AppConfig::default(), Some(err)),
    };
    let _log_guard = init_logging(&dirs, &config)?;
    if let Some(err) = config_error {
        tracing::warn!(%err, "invalid configuration file; using defaults");
    }
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        rdp = rdp_engine::is_supported(),
        freerdp = ?rdp_engine::backend_version(),
        "starting Remote Manager"
    );

    let store =
        Store::open(&dirs.data.join("profiles.sqlite3")).context("cannot open the profile database")?;
    let credentials: Arc<dyn CredentialStore> = Arc::new(KeyringStore);

    let worker_threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 4))
        .unwrap_or(2);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .thread_name("rm-worker")
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;

    let (services, streams) = {
        let _guard = runtime.enter();
        Services::new(
            &config,
            store,
            credentials,
            AppPaths {
                freerdp_dir: dirs.freerdp.clone(),
                downloads_dir: dirs.downloads.clone(),
            },
            runtime.handle().clone(),
        )
    };

    // Remembered window layout; a missing or invalid file gives defaults.
    let ui_prefs_path = UiPrefs::path_in(&dirs.data);
    let layout = ui::LayoutPrefs {
        prefs: UiPrefs::load(&ui_prefs_path),
        path: Some(ui_prefs_path),
    };

    ui::run(services.clone(), streams, layout);

    // The UI already closed sessions on quit; make sure nothing is left.
    // `shutdown_timeout` also lets a pending layout write finish.
    runtime.block_on(services.shutdown(Duration::from_secs(5)));
    runtime.shutdown_timeout(Duration::from_secs(2));
    tracing::info!("Remote Manager stopped");
    Ok(())
}
