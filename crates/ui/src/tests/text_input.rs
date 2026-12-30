//! Text field: composed input (dead keys, input methods), masking and limits.

use std::ops::Range;

use gpui::EntityInputHandler;

use super::*;
use crate::text_input::TextInput;

/// What the system sends while a character is being composed.
fn compose(input: &Entity<TextInput>, cx: &mut VisualTestContext, text: &str, selected: Range<usize>) {
    cx.update(|window, cx| {
        input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, text, Some(selected), window, cx);
        });
    });
    // Drawn with the cursor where the system put it.
    cx.run_until_parked();
}

fn commit(input: &Entity<TextInput>, cx: &mut VisualTestContext, text: &str) {
    cx.update(|window, cx| {
        input.update(cx, |i, cx| i.replace_text_in_range(None, text, window, cx));
    });
    cx.run_until_parked();
}

/// Text and selection in UTF-16 units, as the system sees them.
fn read(input: &Entity<TextInput>, cx: &mut VisualTestContext) -> (String, Range<usize>) {
    cx.update(|window, cx| {
        input.update(cx, |i, cx| {
            let selected = i.selected_text_range(true, window, cx).expect("selection").range;
            (i.text().to_owned(), selected)
        })
    })
}

#[gpui::test]
fn composed_characters_keep_the_cursor_between_characters(cx: &mut TestAppContext) {
    for masked in [true, false] {
        let (input, cx) = cx.add_window_view(|_, cx| {
            let input = TextInput::new(cx, "");
            if masked { input.masked() } else { input }
        });
        cx.update(|window, cx| window.focus(&input.focus_handle(cx)));

        // Dead key after a letter: two bytes, one UTF-16 unit.
        commit(&input, cx, "a");
        compose(&input, cx, "¨", 1..1);
        assert_eq!(read(&input, cx), ("a¨".into(), 2..2));
        commit(&input, cx, "ë");
        assert_eq!(read(&input, cx), ("aë".into(), 2..2));

        // Input method after accented text, part of it selected.
        compose(&input, cx, "日本", 1..2);
        assert_eq!(read(&input, cx), ("aë日本".into(), 3..4));
        // Two UTF-16 units for one character.
        compose(&input, cx, "😀", 2..2);
        assert_eq!(read(&input, cx), ("aë😀".into(), 4..4));
    }
}

#[gpui::test]
fn control_characters_and_long_text_are_refused(cx: &mut TestAppContext) {
    let (input, cx) = cx.add_window_view(|_, cx| TextInput::new(cx, "").with_max_len(4));
    commit(&input, cx, "a\u{1b}\nb");
    assert_eq!(read(&input, cx).0, "ab");
    compose(&input, cx, "\u{7}c\r", 1..1);
    assert_eq!(read(&input, cx), ("abc".into(), 3..3));

    // The limit is in bytes: "abc" is replaced, then five bytes are refused.
    commit(&input, cx, "é");
    assert_eq!(read(&input, cx).0, "abé");
    compose(&input, cx, "x", 1..1);
    commit(&input, cx, "y");
    assert_eq!(read(&input, cx).0, "abé");
}
