// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A key shown as a label ("Ctrl", "Shift+F2").

use gpui::{App, SharedString, StyleRefinement, Window, div, prelude::*};

use crate::theme;

/// A key as a label: a subtle filled block, no outline, 12 px muted text. Everywhere a key is
/// shown on its own (Settings' shortcuts, View options, the hints along the palette's and Quick
/// Look's bottom edges); a menu's or the palette's shortcut column stays plain text, as in
/// Windows' menus.
#[derive(IntoElement)]
#[must_use]
pub struct Keycap {
    text: SharedString,
    refine: StyleRefinement,
}

impl Keycap {
    /// A keycap reading `text`.
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            refine: StyleRefinement::default(),
        }
    }
}

impl Styled for Keycap {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl RenderOnce for Keycap {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self { text, refine } = self;
        let mut el = div()
            .flex_none()
            .px(theme::s_6())
            .rounded(theme::r_4())
            .bg(theme::wash_strong())
            .text_size(theme::fs_12())
            .text_color(theme::text_muted())
            .whitespace_nowrap()
            .child(text);
        el.style().refine(&refine);
        el
    }
}
