//! Updates from GitHub Releases (ADR 0018): check once per start, install
//! on request, start the new version after shutdown.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use updater::install::Layout;
use updater::{Endpoints, Platform, Release, UpdateError, Updater, Version, archive};

use crate::events::AppEvent;

/// Delay before the check, so that it never competes with the start-up.
const CHECK_DELAY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
enum State {
    Idle,
    Available(Release),
    Installing,
    Installed,
}

/// Update state shared by the services.
pub(crate) struct UpdateService {
    check_at_startup: bool,
    current: Option<Version>,
    layout: Option<Layout>,
    state: Mutex<State>,
    restart: AtomicBool,
}

impl UpdateService {
    pub(crate) fn new(check_at_startup: bool) -> Self {
        Self {
            check_at_startup,
            current: Version::parse(env!("CARGO_PKG_VERSION")).ok(),
            layout: Layout::current(),
            state: Mutex::new(State::Idle),
            restart: AtomicBool::new(false),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Removes the leftovers of a previous update, then (unless disabled)
    /// checks for a newer release and announces it.
    pub(crate) async fn start(&self, events: mpsc::Sender<AppEvent>, shutdown: CancellationToken) {
        if let Some(layout) = self.layout.clone() {
            let _ = tokio::task::spawn_blocking(move || layout.cleanup()).await;
        }
        if !self.check_at_startup {
            return;
        }
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(CHECK_DELAY) => {}
        }
        match self.check(&events, &shutdown).await {
            Ok(true) => {}
            Ok(false) => tracing::debug!("the application is up to date"),
            // Not shown: being offline is not an error worth a notice.
            Err(err) => tracing::info!(%err, "update check failed"),
        }
    }

    /// Asks GitHub for a newer release and announces it with
    /// [`AppEvent::UpdateAvailable`]. Returns whether one exists. An update
    /// already being installed or installed is left as it is.
    pub(crate) async fn check(
        &self,
        events: &mpsc::Sender<AppEvent>,
        shutdown: &CancellationToken,
    ) -> Result<bool, UpdateError> {
        let current = self.current.clone().ok_or(UpdateError::Unsupported)?;
        let updater = Updater::new(current, Endpoints::github())?;
        let release = tokio::select! {
            () = shutdown.cancelled() => return Ok(false),
            result = updater.latest_release() => result?,
        };
        let Some(release) = release else {
            return Ok(false);
        };
        tracing::info!(version = %release.version, "a newer version is available");
        let event = AppEvent::UpdateAvailable {
            version: release.version.to_string(),
            page_url: release.page_url.clone(),
            installable: self.installable(),
            notes: release
                .notes
                .iter()
                .map(|notes| (notes.version.to_string(), notes.text.clone()))
                .collect(),
        };
        {
            let mut state = self.state();
            if matches!(*state, State::Installing | State::Installed) {
                return Ok(true);
            }
            *state = State::Available(release);
        }
        let _ = events.send(event).await;
        Ok(true)
    }

    /// Whether this copy can replace itself.
    pub(crate) fn installable(&self) -> bool {
        self.layout.is_some() && Platform::current().is_some()
    }

    /// Downloads, verifies and installs the available release. Reports
    /// progress and the outcome as events.
    pub(crate) async fn install(&self, events: mpsc::Sender<AppEvent>, shutdown: CancellationToken) {
        let release = {
            let mut state = self.state();
            match &*state {
                State::Available(release) => {
                    let release = release.clone();
                    *state = State::Installing;
                    release
                }
                // Already installing or installed, or nothing to install.
                _ => return,
            }
        };
        let outcome = tokio::select! {
            () = shutdown.cancelled() => Err(UpdateError::Io("the application is closing".to_owned())),
            result = self.download_and_apply(&release, &events) => result,
        };
        match outcome {
            Ok(()) => {
                tracing::info!(version = %release.version, "update installed");
                *self.state() = State::Installed;
                let _ = events
                    .send(AppEvent::UpdateInstalled {
                        version: release.version.to_string(),
                    })
                    .await;
            }
            Err(err) => {
                tracing::warn!(%err, "update failed");
                *self.state() = State::Available(release);
                let _ = events
                    .send(AppEvent::UpdateFailed {
                        message: err.to_string(),
                    })
                    .await;
            }
        }
    }

    async fn download_and_apply(
        &self,
        release: &Release,
        events: &mpsc::Sender<AppEvent>,
    ) -> Result<(), UpdateError> {
        let (Some(layout), Some(platform), Some(current)) =
            (self.layout.clone(), Platform::current(), self.current.clone())
        else {
            return Err(UpdateError::Unsupported);
        };
        if layout.translocated() {
            return Err(UpdateError::Translocated);
        }
        let staging = layout.staging_dir().ok_or(UpdateError::Unsupported)?;
        let fresh = staging.clone();
        blocking(move || remove_if_exists(&fresh)).await?;

        let updater = Updater::new(current, Endpoints::github())?;
        let progress_events = events.clone();
        let last = Mutex::new(0u64);
        let report = move |done: u64, total: Option<u64>| {
            let mut last = last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // One event per MiB, and the last one.
            if done - *last >= 1024 * 1024 || Some(done) == total {
                *last = done;
                let _ = progress_events.try_send(AppEvent::UpdateProgress { done, total });
            }
        };
        let archive_path = updater
            .download(release, platform, &staging.join("download"), &report)
            .await?;

        let extracted = staging.join("new");
        blocking(move || {
            archive::extract(&archive_path, &extracted)?;
            layout.apply(&extracted)
        })
        .await
    }

    /// Asks for the installed version to be started once the application
    /// has shut down. Returns `false` when no update is installed.
    pub(crate) fn request_restart(&self) -> bool {
        let installed = matches!(*self.state(), State::Installed);
        self.restart.store(installed, Ordering::SeqCst);
        installed
    }

    /// Starts the installed version if a restart was requested. Called
    /// after the shutdown.
    pub(crate) fn restart_if_requested(&self) {
        if !self.restart.swap(false, Ordering::SeqCst) {
            return;
        }
        if let Some(layout) = &self.layout
            && let Err(err) = layout.restart()
        {
            tracing::error!(%err, "cannot start the updated application");
        }
    }
}

fn remove_if_exists(path: &Path) -> Result<(), UpdateError> {
    match std::fs::remove_dir_all(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err.into()),
        _ => Ok(()),
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, UpdateError> + Send + 'static,
) -> Result<T, UpdateError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| UpdateError::Io("the update task stopped".to_owned()))?
}
