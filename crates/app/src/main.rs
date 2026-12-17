//! Pearl Solutions Remote Client entry point: paths, logging, storage,
//! credential store, Tokio runtime and GPUI application.

// Release builds on Windows are GUI applications: no console window opens
// next to the main window. Diagnostics go to the log files.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod legacy;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use application::{AppConfig, AppPaths, Services, UiPrefs};
use credentials::{CredentialStore, KeyringStore, MigratingStore};
use storage::Store;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::writer::MakeWriterExt;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Environment variable overriding the log filter (e.g. `debug`).
const LOG_ENV: &str = "PEARL_REMOTE_CLIENT_LOG";
/// Former name of [`LOG_ENV`] (Remote Manager), still honoured.
const LEGACY_LOG_ENV: &str = "REMOTE_MANAGER_LOG";
/// Prefix of the daily log files.
const LOG_PREFIX: &str = "pearl-solutions-remote-client";
/// Log directives applied after the configured filter, whatever its level:
/// suppaftp logs commands, paths and server replies (ADR 0022), and russh's
/// agent client dumps agent frames, key comments included (ADR 0020).
const QUIET_DIRECTIVES: [&str; 2] = ["suppaftp=error", "russh::keys::agent=info"];

struct Dirs {
    config: PathBuf,
    data: PathBuf,
    logs: PathBuf,
    freerdp: PathBuf,
    downloads: PathBuf,
    /// Moves of former directories, logged once logging works.
    adoptions: Vec<(&'static str, legacy::Adoption)>,
}

fn dirs() -> Result<Dirs> {
    let project = directories::ProjectDirs::from("com", "PearlSolutions", "RemoteClient")
        .context("cannot determine the user directories (no home directory?)")?;
    // Directories of the former product name (Remote Manager), adopted when
    // the new ones do not exist yet (ADR 0016).
    let former = directories::ProjectDirs::from("com", "PearlSolutions", "RemoteManager");
    let mut adoptions = Vec::new();
    let mut adopt = |what: &'static str, current: &Path, legacy: Option<&Path>| -> PathBuf {
        let Some(legacy) = legacy else {
            return current.to_path_buf();
        };
        let (dir, outcome) = legacy::adopt_legacy_dir(legacy, current);
        if outcome != legacy::Adoption::Current {
            adoptions.push((what, outcome));
        }
        dir
    };
    let data = adopt(
        "data",
        project.data_local_dir(),
        former.as_ref().map(|f| f.data_local_dir()),
    );
    // On macOS the configuration and data directories are the same: it was
    // adopted (or kept) once above, so follow that outcome.
    let shared = former
        .as_ref()
        .is_some_and(|f| f.config_dir() == f.data_local_dir())
        && project.config_dir() == project.data_local_dir();
    let config = if shared {
        data.clone()
    } else {
        adopt(
            "configuration",
            project.config_dir(),
            former.as_ref().map(|f| f.config_dir()),
        )
    };
    let downloads = directories::UserDirs::new()
        .and_then(|u| u.download_dir().map(Path::to_path_buf))
        .unwrap_or_else(|| data.join("downloads"));
    Ok(Dirs {
        config,
        logs: data.join("logs"),
        freerdp: data.join("freerdp"),
        data,
        downloads,
        adoptions,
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
        .filename_prefix(LOG_PREFIX)
        .filename_suffix("log")
        .max_log_files(config.logging.max_files)
        .build(&dirs.logs)
        .context("cannot open the log directory")?;
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let filter = std::env::var(LOG_ENV)
        .or_else(|_| std::env::var(LEGACY_LOG_ENV))
        .ok()
        .and_then(|v| EnvFilter::try_new(v).ok())
        .or_else(|| EnvFilter::try_new(&config.logging.level).ok())
        .unwrap_or_else(|| EnvFilter::new("info"));
    let filter = QUIET_DIRECTIVES
        .iter()
        .filter_map(|d| d.parse().ok())
        .fold(filter, EnvFilter::add_directive);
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

/// Largest `panic.log` the panic hook still appends to.
const PANIC_LOG_MAX_BYTES: u64 = 1024 * 1024;

/// Writes panics to the logs too: the Windows release has no console, so
/// the default hook's message on stderr is lost.
fn log_panics(logs: &Path) {
    let file = logs.join("panic.log");
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let line = panic_line(info.payload(), info.location());
        let thread = std::thread::current();
        let thread = thread.name().unwrap_or("unnamed");
        tracing::error!(thread, "{line}");
        // Also written right away: a panic on the UI thread aborts the
        // process before the background log writer gets to it.
        let room = std::fs::metadata(&file).map_or(true, |m| m.len() < PANIC_LOG_MAX_BYTES);
        if room && let Ok(mut out) = std::fs::OpenOptions::new().create(true).append(true).open(&file) {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let _ = writeln!(out, "unix time {now}, thread {thread}: {line}");
        }
        default_hook(info);
    }));
}

/// One line describing a panic. Only literal messages are kept: a
/// formatted one may quote user data (a bad string slice quotes the text,
/// which can be a password or terminal output).
fn panic_line(payload: &(dyn std::any::Any + Send), location: Option<&std::panic::Location<'_>>) -> String {
    let message = payload
        .downcast_ref::<&'static str>()
        .copied()
        .unwrap_or("formatted message left out");
    match location {
        Some(at) => format!("panic at {}:{}: {message}", at.file(), at.line()),
        None => format!("panic: {message}"),
    }
}

/// The running build; the `PEARL_BUILD_*` values come from `build.rs`.
fn build_info() -> ui::BuildInfo {
    ui::BuildInfo {
        version: env!("CARGO_PKG_VERSION"),
        commit: env!("PEARL_BUILD_COMMIT"),
        commit_date: env!("PEARL_BUILD_COMMIT_DATE"),
        modified: env!("PEARL_BUILD_MODIFIED") == "true",
        built_at: env!("PEARL_BUILD_TIME"),
        profile: env!("PEARL_BUILD_PROFILE"),
        target: env!("PEARL_BUILD_TARGET"),
        rustc: env!("PEARL_BUILD_RUSTC"),
        freerdp: rdp_engine::backend_version(),
        executable: std::env::current_exe().ok(),
    }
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
    log_panics(&dirs.logs);
    if let Some(err) = config_error {
        tracing::warn!(%err, "invalid configuration file; using defaults");
    }
    for (what, outcome) in &dirs.adoptions {
        match outcome {
            legacy::Adoption::Moved => {
                tracing::info!(
                    directory = what,
                    "moved the Remote Manager directory to its new name"
                );
            }
            legacy::Adoption::KeptLegacy(kind) => tracing::warn!(
                directory = what,
                error = ?kind,
                "could not rename the Remote Manager directory; using it in place"
            ),
            legacy::Adoption::Current => {}
        }
    }
    let build = build_info();
    tracing::info!(
        version = build.version,
        commit = build.commit,
        modified = build.modified,
        rdp = rdp_engine::is_supported(),
        freerdp = ?build.freerdp,
        "starting Pearl Solutions Remote Client"
    );

    let store =
        Store::open(&dirs.data.join("profiles.sqlite3")).context("cannot open the profile database")?;
    // Secrets saved under the former service name move on first use.
    let credentials: Arc<dyn CredentialStore> = Arc::new(MigratingStore::new(
        KeyringStore::new(credentials::SERVICE),
        KeyringStore::new(credentials::LEGACY_SERVICE),
    ));

    let worker_threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 4))
        .unwrap_or(2);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .thread_name("pearl-worker")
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

    // Leftovers of a previous update, then the update check (ADR 0018).
    services.start_update_check();

    // Remembered window layout; a missing or invalid file gives defaults.
    let ui_prefs_path = UiPrefs::path_in(&dirs.data);
    let layout = ui::LayoutPrefs {
        prefs: UiPrefs::load(&ui_prefs_path),
        path: Some(ui_prefs_path),
    };

    ui::run(services.clone(), streams, layout, build);

    // The UI already closed sessions on quit; make sure nothing is left.
    // `shutdown_timeout` also lets a pending layout write finish.
    runtime.block_on(services.shutdown(Duration::from_secs(5)));
    runtime.shutdown_timeout(Duration::from_secs(2));
    tracing::info!("Pearl Solutions Remote Client stopped");
    // "Restart now" after an update: start the new version last.
    services.restart_if_requested();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_lines_keep_literal_messages_only() {
        let literal: Box<dyn std::any::Any + Send> = Box::new("index out of range");
        let formatted: Box<dyn std::any::Any + Send> = Box::new(String::from("byte index 3 of `hunter2`"));
        let at = std::panic::Location::caller();
        let line = panic_line(literal.as_ref(), Some(at));
        assert!(line.starts_with("panic at "), "{line}");
        assert!(line.ends_with(": index out of range"), "{line}");
        let line = panic_line(formatted.as_ref(), None);
        assert_eq!(line, "panic: formatted message left out");
        assert!(!line.contains("hunter2"));
    }

    #[test]
    fn noisy_targets_stay_quiet_at_debug() {
        let filter = QUIET_DIRECTIVES.iter().fold(EnvFilter::new("debug"), |f, d| {
            f.add_directive(d.parse().expect("valid directive"))
        });
        let text = filter.to_string();
        for directive in QUIET_DIRECTIVES {
            assert!(text.contains(directive), "{text}");
        }
    }
}
