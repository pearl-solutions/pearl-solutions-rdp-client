//! GPUI presentation layer.
//!
//! The UI only renders state and sends typed commands. Network, storage,
//! credential and decoding work runs on the Tokio runtime owned by the
//! application services; results come back as events or task results.

mod brand;
mod profile_editor;
mod rdp_view;
mod root;
mod sftp_panel;
mod state;
mod terminal_view;
mod text_input;
mod theme;
mod widgets;

#[cfg(test)]
mod tests;

use std::time::Duration;

use application::{EventStreams, Services};
use gpui::{AppContext, Application};

use crate::state::AppState;

/// Time allowed for sessions to close when the application quits.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs the GPUI application until the last window is closed. Blocks the
/// calling thread (the UI thread).
pub fn run(services: Services, streams: EventStreams) {
    Application::new().run(move |cx| {
        text_input::bind_keys(cx);
        let state = cx.new(|cx| {
            let mut state = AppState::new(services.clone());
            state.reload_catalog(cx);
            state
        });

        // Pump session and application events into the UI state. Tokio
        // channels can be awaited from GPUI's executor.
        let EventStreams {
            sessions: mut session_events,
            app: mut app_events,
        } = streams;
        let session_state = state.clone();
        cx.spawn(async move |cx| {
            while let Some(event) = session_events.recv().await {
                if session_state
                    .update(cx, |s, cx| s.on_session_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let app_state = state.clone();
        cx.spawn(async move |cx| {
            while let Some(event) = app_events.recv().await {
                if app_state.update(cx, |s, cx| s.on_app_event(event, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        // Controlled shutdown: close every session before exiting.
        let quit_services = services.clone();
        cx.on_app_quit(move |_| {
            let services = quit_services.clone();
            let runtime = services.runtime().clone();
            let handle = runtime.spawn(async move {
                services.shutdown(SHUTDOWN_TIMEOUT).await;
            });
            async move {
                let _ = handle.await;
            }
        })
        .detach();

        if root::open_window(state, cx).is_none() {
            tracing::error!("could not open the main window");
            cx.quit();
        }
        cx.activate(true);
    });
}
