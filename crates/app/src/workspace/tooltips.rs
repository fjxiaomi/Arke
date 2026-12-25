// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tooltips: plain text below the pointer, or below a toolbar control, and hidden in a window
//! while a sidebar menu is open there.

use std::rc::Rc;

use gpui::{AnyElement, App, Context, SharedString, Window, div, prelude::*, px};

use crate::theme::{self, UiFont as _};

/// Plain text tooltip.
pub(crate) struct Tooltip(pub(crate) SharedString);

thread_local! {
    /// Windows with a sidebar menu open (tab, history): their tooltips stay hidden, so a
    /// button's tooltip never shows over the menu it opened on a right click.
    static MENU_OPEN: std::cell::RefCell<std::collections::HashSet<gpui::WindowId>> =
        std::cell::RefCell::default();
}

pub(super) fn note_menu_open(window: &Window, open: bool) {
    let id = window.window_handle().window_id();
    MENU_OPEN.with_borrow_mut(|set| {
        if open {
            set.insert(id);
        } else {
            set.remove(&id);
        }
    });
}

pub(crate) fn tooltips_hidden(window: &Window) -> bool {
    let id = window.window_handle().window_id();
    MENU_OPEN.with_borrow(|set| set.contains(&id))
}

/// Text tooltip that sits [`theme::tooltip_gap`] below its control instead of at the mouse, so it never
/// covers the neighbouring buttons in a toolbar. `pad` is the empty space above the card, from
/// where gpui puts tooltips (just below the mouse) down to the control's bottom edge plus the gap.
pub(crate) struct TooltipBelow {
    text: SharedString,
    pad: gpui::Pixels,
}

impl Render for TooltipBelow {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().when(!tooltips_hidden(window), |d| {
            d.pt(self.pad).child(tooltip_text(&self.text))
        })
    }
}

/// `.tooltip_below(text)` for toolbar controls: see [`TooltipBelow`].
pub(crate) trait TooltipBelowExt:
    gpui::StatefulInteractiveElement + gpui::ParentElement + Sized
{
    /// Shows `text` 8 px below this control. Adds an invisible probe child that records the
    /// control's bounds each frame (the tooltip builder only knows the mouse position); without
    /// a measurement yet it falls back to gpui's spot under the mouse.
    #[must_use]
    fn tooltip_below(self, text: impl Into<SharedString>) -> Self {
        let text: SharedString = text.into();
        let anchor: std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>> =
            std::rc::Rc::default();
        let probe = Rc::clone(&anchor);
        self.child(
            gpui::canvas(
                move |bounds, _, _| probe.set(Some(bounds)),
                |_, (), _, _| {},
            )
            // Pinned to the corner: without insets an absolute child sits where it would flow
            // (after the control's content, or inside its padding).
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .tooltip(move |window, cx| {
            // gpui places the tooltip 1 px below the mouse.
            let top = window.mouse_position().y + px(1.);
            let pad = anchor.get().map_or(px(0.), |b| {
                (b.bottom() + theme::tooltip_gap() - top).max(px(0.))
            });
            let text = text.clone();
            cx.new(|_| TooltipBelow { text, pad }).into()
        })
    }
}

impl<E: gpui::StatefulInteractiveElement + gpui::ParentElement> TooltipBelowExt for E {}

/// Text tooltip for `.tooltip(...)`.
pub(crate) fn tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let text: SharedString = text.into();
    move |_, cx| cx.new(|_| Tooltip(text.clone())).into()
}

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // gpui puts a tooltip 1 px below the mouse, where the pointer's own arrow covers its
        // corner (#246). Like File Explorer's, it goes below the pointer instead.
        div().when(!tooltips_hidden(window), |d| {
            d.child(below_pointer(tooltip_text(&self.0)))
        })
    }
}

/// `card` far enough down for the pointer to leave it whole.
pub(crate) fn below_pointer(card: AnyElement) -> gpui::Div {
    div().pt(theme::POINTER_CLEARANCE).child(card)
}

/// The bubble with `text` alone in it, which the hint of a drag draws in too (`shelf_hint.rs`).
pub(crate) fn tooltip_text(text: &SharedString) -> AnyElement {
    tooltip_card(text.clone(), wraps_in_tooltip(text))
}

/// Tooltips lay out at minimum size (`max_w` has no effect), so a card with a line this long gets
/// an explicit width to wrap in.
pub(crate) fn wraps_in_tooltip(line: &str) -> bool {
    line.chars().count() > 48
}

/// The tooltip bubble itself; `long` as [`wraps_in_tooltip`] says of its longest line. It fades in
/// where it is, as quickly as a context menu (it only shows after the pointer rested, so nothing
/// waits on it).
pub(crate) fn tooltip_card(content: impl IntoElement, long: bool) -> AnyElement {
    let card = div()
        .debug_selector(|| "tooltip-card".to_owned())
        .px(theme::s_8())
        .py(theme::s_4())
        .when(long, |d| d.w(theme::tooltip_max_w()))
        .rounded(theme::r_8())
        .bg(theme::overlay())
        .shadow(theme::elev_tooltip())
        .ui_font()
        .text_size(theme::fs_12())
        .text_color(theme::text())
        .child(content);
    if !crate::motion::enabled() {
        return card.into_any_element();
    }
    gpui::AnimationExt::with_animation(
        card,
        "tooltip-in",
        crate::motion::menu_enter(),
        crate::motion::fade_in,
    )
    .into_any_element()
}
