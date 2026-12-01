//! Small reusable widgets.

use gpui::{ElementId, IntoElement, ParentElement, SharedString, Stateful, Styled, div, prelude::*, px};

use crate::theme;

/// A button. `primary` uses the accent colour.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
) -> Stateful<gpui::Div> {
    let (bg, hover) = if primary {
        (theme::accent(), gpui::rgb(0x4a84f3))
    } else {
        (theme::surface(), gpui::rgb(0x4a4c52))
    };
    div()
        .id(id.into())
        .px_3()
        .py_1()
        .rounded_sm()
        .bg(bg)
        .text_color(theme::text())
        .text_sm()
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(label.into())
}

/// A destructive button.
pub fn danger_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<gpui::Div> {
    div()
        .id(id.into())
        .px_3()
        .py_1()
        .rounded_sm()
        .bg(theme::danger())
        .text_color(theme::text())
        .text_sm()
        .cursor_pointer()
        .hover(|s| s.opacity(0.85))
        .child(label.into())
}

/// A compact button.
pub fn small_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<gpui::Div> {
    div()
        .id(id.into())
        .px_2()
        .py(px(1.0))
        .rounded_sm()
        .bg(theme::surface())
        .text_color(theme::text())
        .text_xs()
        .cursor_pointer()
        .hover(|s| s.bg(gpui::rgb(0x4a4c52)))
        .child(label.into())
}

/// A labelled form row.
pub fn field(label: impl Into<SharedString>, input: impl IntoElement) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(div().text_xs().text_color(theme::muted()).child(label.into()))
        .child(input)
}

/// A selectable chip (radio-like option).
pub fn chip(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool) -> Stateful<gpui::Div> {
    div()
        .id(id.into())
        .px_2()
        .py(px(2.0))
        .rounded_sm()
        .border_1()
        .border_color(if selected {
            theme::accent()
        } else {
            theme::border()
        })
        .bg(if selected {
            gpui::rgb(0x2a3f66)
        } else {
            theme::input()
        })
        .text_color(theme::text())
        .text_sm()
        .cursor_pointer()
        .child(label.into())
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
                .w(px(14.0))
                .h(px(14.0))
                .rounded_sm()
                .border_1()
                .border_color(theme::border())
                .bg(if checked { theme::accent() } else { theme::input() }),
        )
        .child(label.into())
}
