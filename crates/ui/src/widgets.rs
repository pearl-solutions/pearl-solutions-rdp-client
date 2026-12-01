//! Small reusable widgets.
//!
//! Every clickable widget has a fixed height and centres its label both
//! horizontally and vertically, so rows of mixed widgets line up.

use gpui::{
    ElementId, FontWeight, IntoElement, ParentElement, SharedString, Stateful, Styled, div, prelude::*, px,
};

use crate::theme;

/// Height of regular buttons and chips.
const BUTTON_HEIGHT: f32 = 30.0;
/// Height of compact buttons.
const SMALL_BUTTON_HEIGHT: f32 = 24.0;

/// Base of every button: a centred, fixed-height label.
fn button_base(id: ElementId, label: SharedString, height: f32) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(height))
        .rounded_md()
        .text_color(theme::text())
        .whitespace_nowrap()
        .cursor_pointer()
        .child(label)
}

/// A button. `primary` uses the accent colour.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
) -> Stateful<gpui::Div> {
    let base = button_base(id.into(), label.into(), BUTTON_HEIGHT)
        .px_4()
        .text_sm()
        .font_weight(FontWeight::MEDIUM);
    if primary {
        base.bg(theme::primary())
            .text_color(theme::on_accent())
            .hover(|s| s.bg(theme::primary_hover()))
    } else {
        base.bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .hover(|s| s.bg(theme::surface_hover()))
    }
}

/// A destructive button.
pub fn danger_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<gpui::Div> {
    button_base(id.into(), label.into(), BUTTON_HEIGHT)
        .px_4()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .bg(theme::danger())
        .hover(|s| s.opacity(0.85))
}

/// A compact button.
pub fn small_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<gpui::Div> {
    button_base(id.into(), label.into(), SMALL_BUTTON_HEIGHT)
        .px(px(10.0))
        .text_xs()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .hover(|s| s.bg(theme::surface_hover()))
}

/// A labelled form row.
pub fn field(label: impl Into<SharedString>, input: impl IntoElement) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_xs().text_color(theme::muted()).child(label.into()))
        .child(input)
}

/// A selectable chip (radio-like option).
pub fn chip(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool) -> Stateful<gpui::Div> {
    button_base(id.into(), label.into(), BUTTON_HEIGHT)
        .min_w(px(72.0))
        .px_3()
        .text_sm()
        .border_1()
        .border_color(if selected {
            theme::accent()
        } else {
            theme::border()
        })
        .bg(if selected {
            theme::accent_soft()
        } else {
            theme::input()
        })
        .when(!selected, |s| s.hover(|s| s.bg(theme::surface())))
}

/// A checkbox-like toggle.
pub fn checkbox(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
) -> Stateful<gpui::Div> {
    div()
        .id(id.into())
        .flex()
        .flex_row()
        .gap_2()
        .items_center()
        .cursor_pointer()
        .text_sm()
        .text_color(theme::text())
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(px(16.0))
                .h(px(16.0))
                .rounded_sm()
                .border_1()
                .border_color(if checked { theme::accent() } else { theme::border() })
                .bg(if checked { theme::accent() } else { theme::input() })
                .text_xs()
                .text_color(theme::on_accent())
                .when(checked, |s| s.child("✓")),
        )
        .child(label.into())
}

/// Text tooltip view.
pub struct Tooltip(SharedString);

impl gpui::Render for Tooltip {
    fn render(&mut self, _window: &mut gpui::Window, _cx: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .shadow_lg()
            .text_xs()
            .text_color(theme::text())
            .child(self.0.clone())
    }
}

/// Builder for `.tooltip(...)` showing `text`.
pub fn tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView + 'static {
    let text = text.into();
    move |_, cx| gpui::AppContext::new(cx, |_| Tooltip(text.clone())).into()
}
