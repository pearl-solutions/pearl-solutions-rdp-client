//! Debouncing of dynamic resolution requests.
//!
//! Dragging a window edge produces a size per frame. Each request makes the
//! server reconfigure its desktop and resend a full frame, so the engine
//! only forwards a size once it has been stable for [`RESIZE_DEBOUNCE`].

use std::time::{Duration, Instant};

use protocol_api::DisplaySize;

/// How long a requested size must stay unchanged before it is sent.
pub const RESIZE_DEBOUNCE: Duration = Duration::from_millis(300);

/// Tracks the latest requested size and the last size sent to the server.
#[derive(Debug, Default)]
pub struct ResizeDebouncer {
    pending: Option<(DisplaySize, Instant)>,
    last_sent: Option<DisplaySize>,
}

impl ResizeDebouncer {
    /// Records a request made at `now`. A request equal to the last sent
    /// size cancels any pending one.
    pub fn request(&mut self, size: DisplaySize, now: Instant) {
        let size = size.normalized();
        if self.last_sent == Some(size) {
            self.pending = None;
        } else if self.pending.map(|(pending, _)| pending) != Some(size) {
            self.pending = Some((size, now));
        }
    }

    /// The size to send at `now`, if one has been stable long enough.
    pub fn due(&self, now: Instant) -> Option<DisplaySize> {
        let (size, since) = self.pending?;
        (now.saturating_duration_since(since) >= RESIZE_DEBOUNCE).then_some(size)
    }

    /// Marks `size` as handled (sent, or rejected and not worth retrying).
    pub fn sent(&mut self, size: DisplaySize) {
        self.last_sent = Some(size);
        if self.pending.map(|(pending, _)| pending) == Some(size) {
            self.pending = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(width: u32, height: u32) -> DisplaySize {
        DisplaySize {
            width,
            height,
            scale_percent: 100,
        }
    }

    #[test]
    fn nothing_is_due_without_a_request() {
        assert_eq!(ResizeDebouncer::default().due(Instant::now()), None);
    }

    #[test]
    fn request_is_due_after_the_debounce_delay() {
        let start = Instant::now();
        let mut debouncer = ResizeDebouncer::default();
        debouncer.request(size(1280, 720), start);
        assert_eq!(debouncer.due(start), None);
        assert_eq!(debouncer.due(start + RESIZE_DEBOUNCE / 2), None);
        assert_eq!(debouncer.due(start + RESIZE_DEBOUNCE), Some(size(1280, 720)));
    }

    #[test]
    fn a_new_size_restarts_the_delay() {
        let start = Instant::now();
        let mut debouncer = ResizeDebouncer::default();
        debouncer.request(size(1280, 720), start);
        let later = start + RESIZE_DEBOUNCE / 2;
        debouncer.request(size(1300, 720), later);
        assert_eq!(debouncer.due(start + RESIZE_DEBOUNCE), None);
        assert_eq!(debouncer.due(later + RESIZE_DEBOUNCE), Some(size(1300, 720)));
    }

    #[test]
    fn repeating_the_same_size_keeps_the_delay() {
        let start = Instant::now();
        let mut debouncer = ResizeDebouncer::default();
        debouncer.request(size(1280, 720), start);
        debouncer.request(size(1280, 720), start + RESIZE_DEBOUNCE / 2);
        assert_eq!(debouncer.due(start + RESIZE_DEBOUNCE), Some(size(1280, 720)));
    }

    #[test]
    fn sent_size_is_not_sent_again() {
        let start = Instant::now();
        let mut debouncer = ResizeDebouncer::default();
        debouncer.request(size(1280, 720), start);
        debouncer.sent(size(1280, 720));
        assert_eq!(debouncer.due(start + RESIZE_DEBOUNCE), None);
        debouncer.request(size(1280, 720), start + RESIZE_DEBOUNCE);
        assert_eq!(debouncer.due(start + RESIZE_DEBOUNCE * 3), None);
    }

    #[test]
    fn going_back_to_the_sent_size_cancels_the_pending_one() {
        let start = Instant::now();
        let mut debouncer = ResizeDebouncer::default();
        debouncer.sent(size(1280, 720));
        debouncer.request(size(1600, 900), start);
        debouncer.request(size(1280, 720), start + Duration::from_millis(10));
        assert_eq!(debouncer.due(start + RESIZE_DEBOUNCE * 2), None);
    }

    #[test]
    fn requests_are_normalized() {
        let start = Instant::now();
        let mut debouncer = ResizeDebouncer::default();
        debouncer.request(size(1281, 10), start);
        assert_eq!(debouncer.due(start + RESIZE_DEBOUNCE), Some(size(1280, 200)));
    }
}
