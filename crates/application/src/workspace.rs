//! Window and tab model, independent of GPUI.
//!
//! A tab is only a *view* of a session: it holds a [`SessionId`], never the
//! connection. Every operation here changes views only; none of them can
//! end a session. Sessions without a view stay in the "detached" list until
//! the user reattaches or explicitly closes them.

use domain::SessionId;

/// Identifies a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WindowId(pub u64);

/// Tabs of one window.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WindowTabs {
    /// Tabs, left to right.
    pub tabs: Vec<SessionId>,
    /// Active tab.
    pub active: Option<SessionId>,
}

/// Window/tab layout.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Workspace {
    windows: Vec<(WindowId, WindowTabs)>,
    detached: Vec<SessionId>,
    next_window: u64,
}

impl Workspace {
    /// Creates an empty workspace.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a new window.
    pub fn add_window(&mut self) -> WindowId {
        self.next_window += 1;
        let id = WindowId(self.next_window);
        self.windows.push((id, WindowTabs::default()));
        id
    }

    /// Windows, in creation order.
    pub fn windows(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.windows.iter().map(|(id, _)| *id)
    }

    /// Tabs of a window.
    pub fn window(&self, id: WindowId) -> Option<&WindowTabs> {
        self.windows.iter().find(|(w, _)| *w == id).map(|(_, t)| t)
    }

    fn window_mut(&mut self, id: WindowId) -> Option<&mut WindowTabs> {
        self.windows.iter_mut().find(|(w, _)| *w == id).map(|(_, t)| t)
    }

    /// Sessions without a view.
    pub fn detached(&self) -> &[SessionId] {
        &self.detached
    }

    /// Window currently showing a session.
    pub fn window_of(&self, session: SessionId) -> Option<WindowId> {
        self.windows
            .iter()
            .find(|(_, t)| t.tabs.contains(&session))
            .map(|(id, _)| *id)
    }

    /// Removes the view of `session` wherever it is (window or detached
    /// list), fixing the active tab of its window.
    fn unlink(&mut self, session: SessionId) {
        self.detached.retain(|s| *s != session);
        for (_, tabs) in &mut self.windows {
            if let Some(pos) = tabs.tabs.iter().position(|s| *s == session) {
                tabs.tabs.remove(pos);
                if tabs.active == Some(session) {
                    tabs.active = tabs
                        .tabs
                        .get(pos)
                        .or_else(|| tabs.tabs.get(pos.wrapping_sub(1)))
                        .or_else(|| tabs.tabs.last())
                        .copied();
                }
            }
        }
    }

    /// Shows a session in a window and activates it. A session has at most
    /// one view: it is moved if already shown elsewhere.
    pub fn open_tab(&mut self, window: WindowId, session: SessionId) -> bool {
        if self.window(window).is_none() {
            return false;
        }
        self.unlink(session);
        if let Some(tabs) = self.window_mut(window) {
            tabs.tabs.push(session);
            tabs.active = Some(session);
        }
        true
    }

    /// Activates a tab (switching tabs never touches sessions).
    pub fn activate(&mut self, window: WindowId, session: SessionId) -> bool {
        match self.window_mut(window) {
            Some(tabs) if tabs.tabs.contains(&session) => {
                tabs.active = Some(session);
                true
            }
            _ => false,
        }
    }

    /// Removes the view of a session but keeps the session.
    pub fn detach(&mut self, session: SessionId) -> bool {
        if self.window_of(session).is_none() {
            return false;
        }
        self.unlink(session);
        self.detached.push(session);
        true
    }

    /// Moves a tab to another window.
    pub fn move_tab(&mut self, session: SessionId, to: WindowId) -> bool {
        self.window_of(session).is_some() && self.open_tab(to, session)
    }

    /// Places the tab of a shown session at `index` in `window` (clamped to
    /// the number of tabs), e.g. when a tab is dragged. Indexes are those of
    /// the tab list *before* the move, so dropping a tab on another tab
    /// takes that tab's place: it lands after it when moved rightwards and
    /// before it when moved leftwards.
    ///
    /// The tab keeps its active state within its window; a tab moved from
    /// another window becomes the active tab of `window`. Detached sessions
    /// are not placed (use [`Workspace::open_tab`]). Only views change.
    pub fn place_tab(&mut self, window: WindowId, session: SessionId, index: usize) -> bool {
        let Some(from) = self.window_of(session) else {
            return false;
        };
        if self.window(window).is_none() {
            return false;
        }
        let same_window = from == window;
        let was_active = self.window(from).and_then(|t| t.active) == Some(session);
        self.unlink(session);
        let Some(tabs) = self.window_mut(window) else {
            return false;
        };
        let index = index.min(tabs.tabs.len());
        tabs.tabs.insert(index, session);
        if was_active || !same_window {
            tabs.active = Some(session);
        }
        true
    }

    /// Closes a window. Its sessions become detached (the caller decides
    /// explicitly whether to close them). Returns those sessions.
    pub fn close_window(&mut self, window: WindowId) -> Vec<SessionId> {
        let Some(pos) = self.windows.iter().position(|(w, _)| *w == window) else {
            return Vec::new();
        };
        let (_, tabs) = self.windows.remove(pos);
        self.detached.extend(tabs.tabs.iter().copied());
        tabs.tabs
    }

    /// Forgets a session (after it was explicitly closed).
    pub fn remove_session(&mut self, session: SessionId) {
        self.unlink(session);
    }

    /// Adds a session to the detached list if it has no view (e.g. a
    /// session opened while no window exists).
    pub fn ensure_known(&mut self, session: SessionId) {
        if self.window_of(session).is_none() && !self.detached.contains(&session) {
            self.detached.push(session);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use domain::{ProfileId, Protocol, SessionStatus};
    use protocol_api::EngineFactory;
    use session_manager::testing::{MockBehavior, MockFactory};
    use session_manager::{OpenSession, SessionEvent, SessionManager, SessionManagerConfig};
    use tokio::sync::mpsc;

    use super::*;

    #[test]
    fn tabs_open_activate_and_move() {
        let mut ws = Workspace::new();
        let w1 = ws.add_window();
        let w2 = ws.add_window();
        let (a, b) = (SessionId::new(), SessionId::new());
        assert!(ws.open_tab(w1, a));
        assert!(ws.open_tab(w1, b));
        assert_eq!(ws.window(w1).and_then(|t| t.active), Some(b));
        assert!(ws.activate(w1, a));
        assert!(ws.move_tab(a, w2));
        assert_eq!(ws.window(w1).map(|t| t.tabs.clone()), Some(vec![b]));
        assert_eq!(ws.window(w1).and_then(|t| t.active), Some(b));
        assert_eq!(ws.window_of(a), Some(w2));
        // A session is never shown twice.
        assert!(ws.open_tab(w1, a));
        assert_eq!(ws.window(w2).map(|t| t.tabs.len()), Some(0));
    }

    #[test]
    fn detach_and_reattach() {
        let mut ws = Workspace::new();
        let w = ws.add_window();
        let s = SessionId::new();
        ws.open_tab(w, s);
        assert!(ws.detach(s));
        assert_eq!(ws.detached(), &[s]);
        assert!(!ws.detach(s));
        assert!(ws.open_tab(w, s));
        assert!(ws.detached().is_empty());
    }

    #[test]
    fn closing_a_window_detaches_its_sessions() {
        let mut ws = Workspace::new();
        let w = ws.add_window();
        let (a, b) = (SessionId::new(), SessionId::new());
        ws.open_tab(w, a);
        ws.open_tab(w, b);
        assert_eq!(ws.close_window(w), vec![a, b]);
        assert_eq!(ws.detached(), &[a, b]);
        assert!(ws.window(w).is_none());
        ws.remove_session(a);
        assert_eq!(ws.detached(), &[b]);
    }

    #[test]
    fn tabs_are_reordered_by_dropping_them_on_another_tab() {
        let mut ws = Workspace::new();
        let w = ws.add_window();
        let [a, b, c, d] = [
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
        ];
        for s in [a, b, c, d] {
            ws.open_tab(w, s);
        }
        ws.activate(w, b);
        let order = |ws: &Workspace| ws.window(w).map(|t| t.tabs.clone()).unwrap_or_default();
        // Rightwards: `a` dropped on `c` lands after it.
        assert!(ws.place_tab(w, a, 2));
        assert_eq!(order(&ws), vec![b, c, a, d]);
        // Leftwards: `d` dropped on `b` lands before it.
        assert!(ws.place_tab(w, d, 0));
        assert_eq!(order(&ws), vec![d, b, c, a]);
        // Past the end: clamped to the last position.
        assert!(ws.place_tab(w, b, usize::MAX));
        assert_eq!(order(&ws), vec![d, c, a, b]);
        // Dropped on itself: unchanged.
        assert!(ws.place_tab(w, c, 1));
        assert_eq!(order(&ws), vec![d, c, a, b]);
        // The active tab never changes while reordering.
        assert_eq!(ws.window(w).and_then(|t| t.active), Some(b));
        assert!(ws.place_tab(w, b, 0));
        assert_eq!(ws.window(w).and_then(|t| t.active), Some(b));
        assert_eq!(order(&ws), vec![b, d, c, a]);
    }

    #[test]
    fn placing_a_tab_from_another_window_moves_and_activates_it() {
        let mut ws = Workspace::new();
        let w1 = ws.add_window();
        let w2 = ws.add_window();
        let [a, b, c] = [SessionId::new(), SessionId::new(), SessionId::new()];
        ws.open_tab(w1, a);
        ws.open_tab(w1, b);
        ws.open_tab(w2, c);
        assert!(ws.place_tab(w2, b, 0));
        assert_eq!(ws.window(w2).map(|t| t.tabs.clone()), Some(vec![b, c]));
        assert_eq!(ws.window(w2).and_then(|t| t.active), Some(b));
        assert_eq!(ws.window(w1).map(|t| t.tabs.clone()), Some(vec![a]));
        assert_eq!(ws.window(w1).and_then(|t| t.active), Some(a));
    }

    #[test]
    fn placing_unknown_or_detached_tabs_is_rejected() {
        let mut ws = Workspace::new();
        let w = ws.add_window();
        let (a, detached) = (SessionId::new(), SessionId::new());
        ws.open_tab(w, a);
        ws.open_tab(w, detached);
        ws.detach(detached);
        assert!(!ws.place_tab(w, detached, 0));
        assert!(!ws.place_tab(w, SessionId::new(), 0));
        assert!(!ws.place_tab(WindowId(999), a, 0));
        assert_eq!(ws.window(w).map(|t| t.tabs.clone()), Some(vec![a]));
        assert_eq!(ws.detached(), &[detached]);
    }

    #[test]
    fn invalid_operations_are_rejected() {
        let mut ws = Workspace::new();
        let w = ws.add_window();
        let s = SessionId::new();
        assert!(!ws.activate(w, s));
        assert!(!ws.move_tab(s, w));
        assert!(!ws.open_tab(WindowId(999), s));
        assert!(ws.close_window(WindowId(999)).is_empty());
    }

    /// Phase 1 gate: a session survives tab switching, moving, detaching
    /// and window closing; only an explicit close ends it.
    #[tokio::test]
    async fn view_operations_never_terminate_sessions() {
        let (tx, mut rx) = mpsc::channel(1024);
        let manager = SessionManager::new(
            SessionManagerConfig::default(),
            tx,
            tokio::runtime::Handle::current(),
        );
        let factory = MockFactory::new(MockBehavior::Echo);
        let open = || {
            manager
                .open(OpenSession {
                    profile_id: ProfileId::new(),
                    title: "s".into(),
                    protocol: Protocol::Ssh,
                    kind: domain::SessionKind::Terminal,
                    surface: factory.surface(),
                    factory: Arc::clone(&factory) as Arc<dyn EngineFactory>,
                })
                .expect("open")
        };
        let (a, b) = (open(), open());
        let mut connected = 0;
        while connected < 2 {
            if let Some(SessionEvent::StatusChanged {
                status: SessionStatus::Connected,
                ..
            }) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("event")
            {
                connected += 1;
            }
        }

        let mut ws = Workspace::new();
        let w1 = ws.add_window();
        let w2 = ws.add_window();
        ws.open_tab(w1, a);
        ws.open_tab(w1, b);
        ws.activate(w1, a);
        ws.activate(w1, b);
        ws.place_tab(w1, b, 0);
        ws.move_tab(a, w2);
        ws.detach(b);
        ws.open_tab(w1, b);
        ws.close_window(w2);
        ws.close_window(w1);

        tokio::time::sleep(Duration::from_millis(100)).await;
        for id in [a, b] {
            assert_eq!(
                manager.snapshot(id).map(|s| s.status),
                Some(SessionStatus::Connected)
            );
        }
        assert_eq!(factory.stats.running.load(Ordering::SeqCst), 2);
        assert_eq!(factory.stats.created.load(Ordering::SeqCst), 2);

        // Only the explicit close ends a session.
        manager.close(a).expect("close");
        ws.remove_session(a);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(manager.snapshot(a).is_none());
        assert_eq!(
            manager.snapshot(b).map(|s| s.status),
            Some(SessionStatus::Connected)
        );
        assert_eq!(ws.detached(), &[b]);
    }
}
