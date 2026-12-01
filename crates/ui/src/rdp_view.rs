//! Remote desktop view: displays the shared frame buffer (scaled to fit)
//! and forwards keyboard and mouse input.
//!
//! The view also reports its size in device pixels; the engine asks the
//! server to match it (dynamic resolution) when the server supports it.
//! Otherwise the remote desktop keeps its size and is scaled down to fit.
//!
//! A texture is rebuilt only when the frame changed *and* the view is
//! rendered; the previous texture is released explicitly so the GPU atlas
//! does not grow.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, PoisonError};

use application::Services;
use domain::SessionId;
use gpui::{
    App, Bounds, Context, Corners, FocusHandle, Focusable, KeyDownEvent, KeyUpEvent, Modifiers,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, RenderImage,
    ScrollDelta, ScrollWheelEvent, SharedString, Window, canvas, div, fill, point, prelude::*, px, size,
};
use protocol_api::{
    DisplaySize, EngineCommand, MouseButton as RdpButton, RdpInput, RenderSignal, SharedFrame,
};
use rdp_engine::keymap::scancode_for_key;

use crate::theme;

/// Remote desktop view of one RDP session.
pub struct RdpView {
    session: SessionId,
    frame: SharedFrame,
    signal: Arc<RenderSignal>,
    services: Services,
    focus_handle: FocusHandle,
    image: Option<Arc<RenderImage>>,
    image_generation: u64,
    frame_size: (u32, u32),
    target: Rc<Cell<Option<Bounds<Pixels>>>>,
    requested_size: Rc<Cell<Option<DisplaySize>>>,
    modifiers: Modifiers,
    scancode_keys: HashSet<String>,
    was_focused: bool,
}

impl RdpView {
    /// Creates the view.
    pub fn new(
        session: SessionId,
        frame: SharedFrame,
        signal: Arc<RenderSignal>,
        services: Services,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            session,
            frame,
            signal,
            services,
            focus_handle: cx.focus_handle(),
            image: None,
            image_generation: 0,
            frame_size: (0, 0),
            target: Rc::new(Cell::new(None)),
            requested_size: Rc::new(Cell::new(None)),
            modifiers: Modifiers::default(),
            scancode_keys: HashSet::new(),
            was_focused: false,
        }
    }

    fn send(&self, input: RdpInput) {
        let _ = self
            .services
            .sessions()
            .send(self.session, EngineCommand::Rdp(input));
    }

    /// Releases every key and button on the remote side.
    pub fn release_all(&mut self) {
        self.scancode_keys.clear();
        self.modifiers = Modifiers::default();
        self.send(RdpInput::ReleaseAll);
    }

    fn update_image(&mut self, window: &mut Window) {
        self.signal.clear();
        let frame = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        if frame.is_empty() || frame.generation() == self.image_generation {
            return;
        }
        let (width, height) = (frame.width(), frame.height());
        // The frame is BGRA, which is the layout GPUI expects in
        // RenderImage buffers; it is copied once per rendered change.
        let Some(buffer) = image::RgbaImage::from_raw(width, height, frame.data().to_vec()) else {
            return;
        };
        self.image_generation = frame.generation();
        self.frame_size = (width, height);
        drop(frame);
        let new_image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
        if let Some(old) = self.image.replace(new_image) {
            let _ = window.drop_image(old);
        }
    }

    fn remote_point(&self, position: gpui::Point<Pixels>) -> Option<(u16, u16)> {
        let target = self.target.get()?;
        let (fw, fh) = self.frame_size;
        if fw == 0 || fh == 0 || target.size.width <= px(0.0) || target.size.height <= px(0.0) {
            return None;
        }
        let rx = (position.x - target.left()) / target.size.width;
        let ry = (position.y - target.top()) / target.size.height;
        let x = (rx.clamp(0.0, 1.0) * (fw.saturating_sub(1)) as f32).round();
        let y = (ry.clamp(0.0, 1.0) * (fh.saturating_sub(1)) as f32).round();
        Some((x as u16, y as u16))
    }

    fn button(button: MouseButton) -> Option<RdpButton> {
        match button {
            MouseButton::Left => Some(RdpButton::Left),
            MouseButton::Right => Some(RdpButton::Right),
            MouseButton::Middle => Some(RdpButton::Middle),
            _ => None,
        }
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, _: &mut Context<Self>) {
        window.focus(&self.focus_handle);
        if let (Some(button), Some((x, y))) = (Self::button(event.button), self.remote_point(event.position))
        {
            self.send(RdpInput::MouseButton {
                button,
                down: true,
                x,
                y,
            });
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        if let (Some(button), Some((x, y))) = (Self::button(event.button), self.remote_point(event.position))
        {
            self.send(RdpInput::MouseButton {
                button,
                down: false,
                x,
                y,
            });
        }
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, _: &mut Context<Self>) {
        if let Some((x, y)) = self.remote_point(event.position) {
            self.send(RdpInput::MouseMove { x, y });
        }
    }

    fn on_scroll(&mut self, event: &ScrollWheelEvent, _: &mut Window, _: &mut Context<Self>) {
        let Some((x, y)) = self.remote_point(event.position) else {
            return;
        };
        let (dx, dy) = match event.delta {
            ScrollDelta::Lines(d) => (d.x * 120.0, d.y * 120.0),
            ScrollDelta::Pixels(d) => (f32::from(d.x) * 4.0, f32::from(d.y) * 4.0),
        };
        for (delta, horizontal) in [(dy, false), (dx, true)] {
            let delta = delta.round().clamp(-255.0, 255.0) as i16;
            if delta != 0 {
                self.send(RdpInput::Wheel {
                    delta,
                    horizontal,
                    x,
                    y,
                });
            }
        }
    }

    fn on_modifiers_changed(&mut self, event: &ModifiersChangedEvent, _: &mut Window, _: &mut Context<Self>) {
        let new = event.modifiers;
        let old = self.modifiers;
        for (was, is, name) in [
            (old.shift, new.shift, "shift"),
            (old.control, new.control, "control"),
            (old.alt, new.alt, "alt"),
            (old.platform, new.platform, "platform"),
        ] {
            if was != is
                && let Some(code) = scancode_for_key(name)
            {
                self.send(RdpInput::Key {
                    scancode: code.code,
                    extended: code.extended,
                    down: is,
                });
            }
        }
        self.modifiers = new;
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        let named = keystroke.key.chars().count() > 1;
        let use_scancode = named || m.control || m.alt || m.platform || keystroke.key_char.is_none();
        if use_scancode {
            if let Some(code) = scancode_for_key(&keystroke.key) {
                self.scancode_keys.insert(keystroke.key.clone());
                self.send(RdpInput::Key {
                    scancode: code.code,
                    extended: code.extended,
                    down: true,
                });
            }
        } else if let Some(text) = &keystroke.key_char {
            // Layout-independent text input.
            for unit in text.encode_utf16() {
                self.send(RdpInput::Unicode {
                    code: unit,
                    down: true,
                });
                self.send(RdpInput::Unicode {
                    code: unit,
                    down: false,
                });
            }
        }
        cx.stop_propagation();
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.scancode_keys.remove(&event.keystroke.key)
            && let Some(code) = scancode_for_key(&event.keystroke.key)
        {
            self.send(RdpInput::Key {
                scancode: code.code,
                extended: code.extended,
                down: false,
            });
        }
        cx.stop_propagation();
    }
}

impl Focusable for RdpView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Remote desktop size matching a view of `bounds` on a display with the
/// given scale factor (device pixels, scale factor in percent).
fn display_size_for(bounds: Bounds<Pixels>, scale_factor: f32) -> Option<DisplaySize> {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let width = f32::from(bounds.size.width) * scale;
    let height = f32::from(bounds.size.height) * scale;
    if !(width.is_finite() && height.is_finite()) || width < 1.0 || height < 1.0 {
        return None;
    }
    Some(
        DisplaySize {
            width: width.round() as u32,
            height: height.round() as u32,
            scale_percent: (scale * 100.0).round() as u32,
        }
        .normalized(),
    )
}

fn fit(bounds: Bounds<Pixels>, (fw, fh): (u32, u32)) -> Bounds<Pixels> {
    if fw == 0 || fh == 0 {
        return bounds;
    }
    let scale = (bounds.size.width / px(fw as f32))
        .min(bounds.size.height / px(fh as f32))
        .min(1.0);
    let w = px(fw as f32 * scale);
    let h = px(fh as f32 * scale);
    Bounds::new(
        point(
            bounds.left() + (bounds.size.width - w) / 2.0,
            bounds.top() + (bounds.size.height - h) / 2.0,
        ),
        size(w, h),
    )
}

impl Render for RdpView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.update_image(window);
        let focused = self.focus_handle.is_focused(window);
        if self.was_focused && !focused {
            // Avoid stuck keys on the server when focus leaves the view.
            self.release_all();
        }
        self.was_focused = focused;

        let image = self.image.clone();
        let frame_size = self.frame_size;
        let target = Rc::clone(&self.target);
        let requested_size = Rc::clone(&self.requested_size);
        let services = self.services.clone();
        let session = self.session;
        let area = canvas(
            move |bounds, window, _| {
                // Report size changes only; the engine debounces them. A
                // failed send (session not active) is retried next frame.
                if let Some(size) = display_size_for(bounds, window.scale_factor())
                    && requested_size.get() != Some(size)
                    && services
                        .sessions()
                        .send(session, EngineCommand::RdpResize(size))
                        .is_ok()
                {
                    requested_size.set(Some(size));
                }
                let rect = fit(bounds, frame_size);
                target.set(Some(rect));
                rect
            },
            move |bounds, rect, window, _| {
                window.paint_quad(fill(bounds, gpui::black()));
                if let Some(image) = image {
                    let _ = window.paint_image(rect, Corners::default(), image, 0, false);
                }
            },
        )
        .size_full();

        div()
            .id(SharedString::from(format!("rdp-{}", self.session)))
            .size_full()
            .bg(theme::background())
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .child(area)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(10.0), px(20.0)), size(px(width), px(height)))
    }

    #[test]
    fn display_size_uses_device_pixels() {
        let size = display_size_for(bounds(1000.0, 600.0), 1.5).expect("size");
        assert_eq!((size.width, size.height, size.scale_percent), (1500, 900, 150));
    }

    #[test]
    fn display_size_is_normalized() {
        let size = display_size_for(bounds(1001.0, 50.0), 1.0).expect("size");
        assert_eq!((size.width, size.height, size.scale_percent), (1000, 200, 100));
    }

    #[test]
    fn empty_or_invalid_views_request_nothing() {
        assert_eq!(display_size_for(bounds(0.0, 600.0), 1.0), None);
        assert_eq!(display_size_for(bounds(800.0, f32::NAN), 1.0), None);
        let fallback = display_size_for(bounds(800.0, 600.0), f32::NAN).expect("size");
        assert_eq!(fallback.scale_percent, 100);
    }
}
