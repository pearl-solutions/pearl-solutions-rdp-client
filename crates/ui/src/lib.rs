//! GPUI presentation layer.
//!
//! The UI only renders state and sends typed commands. Network, storage,
//! credential and decoding work runs on the Tokio runtime owned by the
//! application services; results come back as events or task results.

mod brand;
mod file_explorer;
mod i18n;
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

pub use crate::root::BuildInfo;
use crate::state::AppState;
pub use crate::state::LayoutPrefs;

/// Time allowed for sessions to close when the application quits.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs the GPUI application until the last window is closed. Blocks the
/// calling thread (the UI thread). `layout` is the remembered window layout,
/// loaded before the UI starts; changes are saved off the UI thread. `build`
/// describes the running build ("About" dialog).
pub fn run(services: Services, streams: EventStreams, layout: LayoutPrefs, build: BuildInfo) {
    Application::new().run(move |cx| {
        // Before any text is composed (this is the UI thread).
        i18n::set_language(layout.prefs.language.as_deref());
        text_input::bind_keys(cx);
        root::bind_keys(cx);
        let mut font = terminal_view::TerminalFont {
            size: layout.prefs.terminal_font_size,
            ..Default::default()
        };
        if let Some(family) = &layout.prefs.terminal_font_family {
            font.family = family.clone().into();
        }
        cx.set_global(font);
        let state = cx.new(|cx| {
            let mut state = AppState::new(services.clone())
                .with_layout(layout)
                .with_build(build);
            state.reload_catalog(cx);
            state
        });

        let font_state = state.clone();
        cx.observe_global::<terminal_view::TerminalFont>(move |cx| {
            let size = cx.global::<terminal_view::TerminalFont>().size;
            font_state.update(cx, |s, cx| s.remember_terminal_font_size(size, cx));
        })
        .detach();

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

        // Controlled shutdown: close every session before exiting. The
        // layout write (if any) runs on the runtime's blocking pool, which
        // the caller drains before exiting.
        let quit_services = services.clone();
        let quit_state = state.clone();
        cx.on_app_quit(move |cx| {
            quit_state.update(cx, |s, _| s.flush_prefs());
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
