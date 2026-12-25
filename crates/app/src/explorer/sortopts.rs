// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Sort flyout, opened from the Sort button beside the view switcher (#179). At the top the
//! heading, with Ascending and Descending as two arrows at its end, over the columns the folder can
//! be sorted by, two in a row in one track; then "Group by" (#402) and where folders go (#309),
//! each its choices side by side (#2078). What is in use is raised in its track everywhere, and
//! only a box has a mark. "Group by" has not grouped, by the sort's column, and "Other", which
//! shows the column grouped by when it is another and opens a submenu of them, two in a row too, with
//! folders as a group of their own (#995). Last, "Also apply to subfolders" (#2078, #2116), where
//! views are remembered per folder (`folder_views.rs`). Icons and Columns have no column headers,
//! so this is how they are sorted; in Details it is the same as the headers. The background menu's
//! "Sort by" submenu offers the same sorts and groupings, with "Group by" as a submenu of it
//! (`explorer/menu/build.rs`).
//!
//! A sort goes through [`Explorer::set_sort`], as a header click does: the list resorts and the
//! sort is remembered for the folder; so are where folders go and the grouping. The flyout stays
//! open, so a column and a direction can be picked in a row, and so does the submenu after a pick;
//! clicking outside closes it, and Esc closes the submenu, then the flyout. It is only built while
//! open.
//!
//! Its parts line up: the headings, the tracks and the box start at one edge, and the tracks end
//! at one edge. Its width follows the longest of these in the language shown, between
//! [`FLYOUT_W`]'s ends; what still doesn't fit ends in "…" and shows whole in a tooltip.
//!
//! The submenu opens beside the flyout once the pointer rests on "Other", after the context menu's
//! delay, or at once on a click; on the side with room, inside the window. It is drawn in the
//! flyout's own element, so it is in the flyout's dialog for screen readers and the flyout keeps
//! the keys. From the keyboard it works as `explorer/toolbar.rs` says (#322): Up and Down go
//! through the rows, straight up and down among the columns, and into other choices side by side
//! on the one in use; Left and Right go between those in a row, and into and out of the submenu,
//! which Enter and Space open too, on its current choice.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use arke_core::{SortColumn, SortSpec};
use gpui::{
    AnimationExt as _, AnyElement, App, AvailableSpace, Bounds, ClickEvent, Context, Div,
    ElementId, FontWeight, MouseButton, MouseDownEvent, Pixels, ScrollHandle, Stateful, Task,
    Window, anchored, canvas, deferred, div, point, prelude::*, px, svg,
};
use rust_i18n::t;

use super::Explorer;
use super::toolbar::{Choice, Mark, ToolbarStop as _};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::settings::FolderOrder;
use crate::theme;
use crate::workspace::TooltipBelowExt as _;

/// The flyout's narrowest and widest, at 100%: in between, as wide as its longest row needs.
const FLYOUT_W: (f32, f32) = (260., 400.);

/// The same for the submenu.
const SUBMENU_W: (f32, f32) = (190., 400.);

/// How many columns are side by side in a row of the track of them.
const ACROSS: usize = 2;

/// Where folders can go, in the order Settings lists them.
const FOLDER_ORDERS: [FolderOrder; 3] = [
    FolderOrder::First,
    FolderOrder::AlwaysFirst,
    FolderOrder::Mixed,
];

/// The name of where folders go, as Settings gives it.
fn folder_order_label(order: FolderOrder) -> Cow<'static, str> {
    match order {
        FolderOrder::First => t!("settings.folders_first"),
        FolderOrder::AlwaysFirst => t!("settings.folders_always_first"),
        FolderOrder::Mixed => t!("settings.folders_mixed"),
    }
}

/// The same in a word or two, for the flyout's segments under the heading "Folders".
fn folder_order_short(order: FolderOrder) -> Cow<'static, str> {
    match order {
        FolderOrder::First => t!("sort.folders_follow"),
        FolderOrder::AlwaysFirst => t!("settings.folders_always_first"),
        FolderOrder::Mixed => t!("sort.folders_mixed"),
    }
}

/// Where folders can go, with their names as Settings gives them.
pub(super) fn folder_orders() -> [(FolderOrder, Cow<'static, str>); 3] {
    FOLDER_ORDERS.map(|order| (order, folder_order_label(order)))
}

/// Short stable name of a folder order, for test selectors.
const fn folder_order_key(order: FolderOrder) -> &'static str {
    match order {
        FolderOrder::First => "first",
        FolderOrder::AlwaysFirst => "always-first",
        FolderOrder::Mixed => "mixed",
    }
}

/// The columns offered, in the order of the Files app's menu and then the extra ones. Link target
/// has nothing to sort by (see `Col::sort_column`).
pub(crate) const SORT_COLUMNS: [SortColumn; 10] = [
    SortColumn::Name,
    SortColumn::Modified,
    SortColumn::Type,
    SortColumn::Size,
    SortColumn::Created,
    SortColumn::Extension,
    SortColumn::Attributes,
    SortColumn::Dimensions,
    SortColumn::Length,
    SortColumn::Bitrate,
];

/// The column's name, as its Details header shows it.
pub(super) fn column_label(column: SortColumn) -> Cow<'static, str> {
    match column {
        SortColumn::Name => t!("col.name"),
        SortColumn::Modified => t!("col.modified"),
        SortColumn::Type => t!("col.type"),
        SortColumn::Size => t!("col.size"),
        SortColumn::Created => t!("col.created"),
        SortColumn::Extension => t!("col.extension"),
        SortColumn::Attributes => crate::prefs::attributes_title(),
        SortColumn::Dimensions => t!("col.dimensions"),
        // The preview's "Length" row names it already.
        SortColumn::Length => t!("preview.duration"),
        SortColumn::Bitrate => t!("preview.bitrate"),
    }
}

/// Short stable name, for test selectors.
const fn column_key(column: SortColumn) -> &'static str {
    match column {
        SortColumn::Name => "name",
        SortColumn::Modified => "modified",
        SortColumn::Type => "type",
        SortColumn::Size => "size",
        SortColumn::Created => "created",
        SortColumn::Extension => "extension",
        SortColumn::Attributes => "attributes",
        SortColumn::Dimensions => "dimensions",
        SortColumn::Length => "length",
        SortColumn::Bitrate => "bitrate",
    }
}

/// One entry of the "Group by" list (#402, #995). The flyout, its keyboard order and Settings'
/// default grouping (#1748, #1749) all take their entries from [`group_picks`], so they offer
/// the same and in the same order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GroupPick {
    /// Not grouped.
    Off,
    /// Grouped by the sort's own column.
    BySort,
    /// Grouped by this column.
    By(SortColumn),
    /// Folders as a group of their own: a switch, not an alternative to the others.
    FoldersOwn,
}

impl GroupPick {
    /// Its name, as the flyout and Settings show it.
    pub(crate) fn label(self) -> Cow<'static, str> {
        match self {
            Self::Off => t!("menu.group_none"),
            Self::BySort => t!("menu.group_same_as_sort"),
            Self::By(column) => column_label(column),
            Self::FoldersOwn => t!("menu.folders_own_group"),
        }
    }

    /// The flyout's choice for it.
    const fn choice(self) -> Choice {
        match self {
            Self::Off => Choice::GroupOff,
            Self::BySort => Choice::GroupBy(None),
            Self::By(column) => Choice::GroupBy(Some(column)),
            Self::FoldersOwn => Choice::FoldersOwnGroup,
        }
    }
}

/// The "Group by" list in order, for a folder that offers `columns`: not grouped, by the sort's
/// column, by each of `columns`, then folders as a group of their own.
pub(crate) fn group_picks(columns: &[SortColumn]) -> Vec<GroupPick> {
    [GroupPick::Off, GroupPick::BySort]
        .into_iter()
        .chain(columns.iter().copied().map(GroupPick::By))
        .chain([GroupPick::FoldersOwn])
        .collect()
}

/// The flyout's choices in order: the two directions, the `columns`, the groupings, where folders
/// go, and the box for the subfolders where there is one (`subfolders`).
fn sort_choices(columns: &[SortColumn], subfolders: bool) -> Vec<Choice> {
    [Choice::SortOrder(true), Choice::SortOrder(false)]
        .into_iter()
        .chain(columns.iter().copied().map(Choice::SortBy))
        .chain([Choice::GroupOff, Choice::GroupBy(None), Choice::GroupOther])
        .chain(FOLDER_ORDERS.map(Choice::FolderOrder))
        .chain(subfolders.then_some(Choice::ForSubfolders))
        .collect()
}

/// The submenu's entries in order, for a folder that offers `columns`: what [`group_picks`] has
/// beyond the two in the flyout itself.
fn submenu_picks(columns: &[SortColumn]) -> impl Iterator<Item = GroupPick> {
    group_picks(columns)
        .into_iter()
        .filter(|pick| !matches!(pick, GroupPick::Off | GroupPick::BySort))
}

/// Choices drawn side by side: a row for Up and Down, which Left and Right go through.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SideBySide {
    Direction,
    /// This row of the track of columns, the flyout's or the submenu's.
    Columns(usize),
    Grouping,
    Folders,
}

/// The row side by side that the choice `at` of `choices` is in, if it is in one.
fn side_by_side(choices: &[Choice], at: usize) -> Option<SideBySide> {
    let column = |c: &Choice| matches!(c, Choice::SortBy(_) | Choice::GroupBy(Some(_)));
    match choices.get(at)? {
        Choice::SortOrder(_) => Some(SideBySide::Direction),
        Choice::GroupOff | Choice::GroupBy(None) | Choice::GroupOther => Some(SideBySide::Grouping),
        Choice::FolderOrder(_) => Some(SideBySide::Folders),
        choice if column(choice) => {
            let first = choices.iter().position(column)?;
            Some(SideBySide::Columns((at - first) / ACROSS))
        }
        _ => None,
    }
}

/// The first choice of the row side by side that the choice `at` of `choices` is in.
fn row_start(choices: &[Choice], at: usize) -> usize {
    let row = side_by_side(choices, at);
    (0..=at)
        .rev()
        .take_while(|ix| side_by_side(choices, *ix) == row)
        .last()
        .unwrap_or(at)
}

/// Where `choice` is among the children of its list's scroll area, which holds the headings and
/// the lines too, and choices in one track as one child.
const fn child_at(choice: Choice) -> usize {
    match choice {
        Choice::SortBy(_) => 1,
        Choice::GroupOff | Choice::GroupBy(None) | Choice::GroupOther => 3,
        Choice::FolderOrder(_) => 5,
        Choice::ForSubfolders => 7,
        // The submenu's: the columns, a line, the box.
        Choice::FoldersOwnGroup => 2,
        // The directions, beside the first heading, and the submenu's columns.
        _ => 0,
    }
}

/// The open submenu.
#[derive(Clone, Copy)]
struct OpenSubmenu {
    /// It has the keyboard: opened from it, or entered with Right.
    keys: bool,
}

/// The sort flyout's own state: whether it is open, its fade out and its submenu. Only this module
/// changes it; the toolbar and tests ask whether it is open.
pub(crate) struct SortOptions {
    open: bool,
    /// Just closed and fading out.
    closing: Option<crate::motion::Leaving<()>>,
    /// The submenu beside it, kept while the flyout fades out.
    submenu: Option<OpenSubmenu>,
    /// The pointer rests on a choice: after a moment the submenu opens or closes.
    hover: Option<Task<()>>,
    /// Where the flyout's rows are scrolled to, in a window too low for them.
    scroll: ScrollHandle,
    /// The same for the submenu's.
    submenu_scroll: ScrollHandle,
    /// The submenu opened to the left when last drawn: the chevron points there.
    opens_left: Rc<Cell<bool>>,
}

impl SortOptions {
    pub(super) fn new() -> Self {
        Self {
            open: false,
            closing: None,
            submenu: None,
            hover: None,
            scroll: ScrollHandle::new(),
            submenu_scroll: ScrollHandle::new(),
            opens_left: Rc::default(),
        }
    }

    /// The flyout is open.
    pub(crate) const fn is_open(&self) -> bool {
        self.open
    }
}

/// What the flyout's width holds besides its rows' content: its own padding and theirs.
fn around_rows() -> Pixels {
    theme::s_8() * 4.
}

/// A box and the gap after it, before its text.
fn before_text() -> Pixels {
    theme::icon() + theme::s_8()
}

/// How wide a box with the text `label` is when it isn't cut.
fn box_width(label: &str, window: &Window) -> Pixels {
    let text = super::details::text_width(window, label, theme::fs_14(), theme::fw_text());
    before_text() + text.ceil() + px(1.)
}

/// How wide the track of `columns` is when no name is cut, in bold as the one in use is.
fn columns_width(columns: &[SortColumn], window: &Window) -> Pixels {
    let widest = columns
        .iter()
        .map(|column| {
            let label = column_label(*column);
            super::details::text_width(window, &label, theme::fs_13(), theme::FW_STRONG)
        })
        .max()
        .unwrap_or_default();
    (widest.ceil() + px(1.) + theme::s_8() * 2.) * 2. + theme::s_2() * 3.
}

/// How wide a track of segments with these `texts` is when none is cut: their padding, the gaps
/// and the track's own padding, and the chevron one of them may have (`chevron`).
fn segments_width(texts: &[&str], chevron: bool, window: &Window) -> Pixels {
    let texts: Pixels = texts
        .iter()
        .map(|text| {
            // Room for the rounding of each text's own box.
            super::details::text_width(window, text, theme::fs_12(), FontWeight::NORMAL).ceil()
                + px(1.)
                + theme::s_8() * 2.
                + theme::s_2()
        })
        .sum();
    let chevron = if chevron {
        theme::icon_sm() + theme::s_2()
    } else {
        px(0.)
    };
    texts + theme::s_2() + chevron
}

/// The flyout's width for a folder that offers `columns`, from its texts in the language shown:
/// the columns, the groupings, with the longest column "Other" can show, where folders go, and the
/// box for the subfolders. The same whatever is picked.
fn flyout_width(columns: &[SortColumn], window: &Window) -> Pixels {
    let (off, by_sort) = (GroupPick::Off.label(), GroupPick::BySort.label());
    let grouping = columns
        .iter()
        .map(|column| column_label(*column))
        .chain([t!("menu.group_other")])
        .map(|other| segments_width(&[&off, &by_sort, &other], true, window))
        .max()
        .unwrap_or_default();
    let folders = FOLDER_ORDERS.map(folder_order_short);
    let folders = segments_width(&folders.each_ref().map(|name| &**name), false, window);
    let rows = columns_width(columns, window)
        .max(grouping)
        .max(folders)
        .max(box_width(&t!("sort.subfolders"), window));
    (around_rows() + rows).clamp(
        theme::width_for_text(FLYOUT_W.0),
        theme::width_for_text(FLYOUT_W.1),
    )
}

/// A column or a box as drawn: its element id, test selector, name and what picking it does.
struct ChoiceRow {
    id: ElementId,
    selector: String,
    label: Cow<'static, str>,
    choice: Choice,
}

impl ChoiceRow {
    fn column(column: SortColumn) -> Self {
        Self {
            id: ("sort-by", column as usize).into(),
            selector: format!("sort-by-{}", column_key(column)),
            label: column_label(column),
            choice: Choice::SortBy(column),
        }
    }

    fn group(pick: GroupPick) -> Self {
        let (id, selector): (ElementId, String) = match pick {
            GroupPick::Off => ("group-off".into(), "group-off".to_owned()),
            GroupPick::BySort => ("group-by-sort".into(), "group-by-sort".to_owned()),
            GroupPick::By(column) => (
                ("group-by", column as usize).into(),
                format!("group-by-{}", column_key(column)),
            ),
            GroupPick::FoldersOwn => ("folders-own-group".into(), "folders-own-group".to_owned()),
        };
        Self {
            id,
            selector,
            label: pick.label(),
            choice: pick.choice(),
        }
    }

    fn for_subfolders() -> Self {
        Self {
            id: "for-subfolders".into(),
            selector: "for-subfolders".to_owned(),
            label: t!("sort.subfolders"),
            choice: Choice::ForSubfolders,
        }
    }
}

impl Explorer {
    /// The columns this folder can be sorted and grouped by, in the order of [`SORT_COLUMNS`].
    /// A server and an archive list no created time, no picture sizes, no lengths and no bitrates
    /// (reading those would download or unpack every file), so there they are left out of the
    /// flyout, the menus and the headers.
    pub(crate) fn sort_columns(&self) -> Vec<SortColumn> {
        SORT_COLUMNS
            .into_iter()
            .filter(|column| self.sort_offered(*column))
            .collect()
    }

    /// Whether the folder can be sorted by `column` (see [`Self::sort_columns`]).
    pub(super) fn sort_offered(&self, column: SortColumn) -> bool {
        !(self.off_disk()
            && matches!(
                column,
                SortColumn::Created
                    | SortColumn::Dimensions
                    | SortColumn::Length
                    | SortColumn::Bitrate
            ))
    }

    /// Opens or closes the flyout from the keyboard or a screen reader: open, it takes the focus
    /// on the column sorted by.
    fn toggle_sort_options_by_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_sort_options(cx);
        let choice = Choice::SortBy(self.sort.column);
        let at = self.sort_choice_ix(choice);
        if self.sort_options.open {
            self.sort_options.scroll.scroll_to_item(child_at(choice));
        }
        self.flyout_by_key(self.sort_options.open, at, "sort-options", window, cx);
    }

    /// Opens or closes the flyout.
    pub(super) fn toggle_sort_options(&mut self, cx: &mut Context<Self>) {
        if !self.close_sort_options(cx) {
            // One flyout at a time.
            self.close_view_options(cx);
            let options = &mut self.sort_options;
            options.open = true;
            options.closing = None;
            options.submenu = None;
            options.scroll = ScrollHandle::new();
            cx.notify();
        }
    }

    /// Closes the flyout (it fades out); returns whether it was open.
    pub(super) fn close_sort_options(&mut self, cx: &mut Context<Self>) -> bool {
        self.sort_options.hover = None;
        if !std::mem::take(&mut self.sort_options.open) {
            return false;
        }
        crate::motion::Leaving::start(self, (), |this| &mut this.sort_options.closing, cx);
        cx.notify();
        true
    }

    /// Esc: closes the flyout's submenu, or else the flyout; returns whether it closed either.
    pub(super) fn escape_sort_options(&mut self, cx: &mut Context<Self>) -> bool {
        self.close_sort_submenu(cx) || self.close_sort_options(cx)
    }

    /// Closes the flyout's submenu, the keyboard going back to its row if it was in it; returns
    /// whether one was open.
    pub(super) fn close_sort_submenu(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.sort_options.open || self.sort_options.submenu.is_none() {
            return false;
        }
        self.show_sort_submenu(None, cx);
        true
    }

    /// Opens the submenu: with the keyboard in it on its current choice (`keys`), or for the
    /// pointer.
    pub(super) fn open_sort_submenu(&mut self, keys: bool, cx: &mut Context<Self>) {
        self.show_sort_submenu(Some(OpenSubmenu { keys }), cx);
    }

    /// Shows the submenu as `to` says, or closes it. The keyboard leaves it for the segment that
    /// opens it.
    fn show_sort_submenu(&mut self, to: Option<OpenSubmenu>, cx: &mut Context<Self>) {
        self.sort_options.hover = None;
        let was = self.sort_options.submenu.take();
        if was.is_some_and(|was| was.keys) {
            self.flyout.at = self.sort_choice_ix(Choice::GroupOther);
        }
        if let Some(open) = to {
            if was.is_none() {
                self.sort_options.submenu_scroll = ScrollHandle::new();
            }
            self.sort_options.submenu = Some(open);
            if open.keys {
                // On the column grouped by; folders as a group of their own is a switch beside it.
                self.flyout.at = submenu_picks(&self.sort_columns())
                    .map(GroupPick::choice)
                    .position(|c| c != Choice::FoldersOwnGroup && self.sort_choice_on(c, cx))
                    .unwrap_or(0);
            }
        }
        cx.notify();
    }

    /// A screen reader opened or closed the submenu: as Enter on its segment and Esc in it do. The
    /// flyout takes the keyboard if it hasn't it.
    fn toggle_sort_submenu_by_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.sort_choice_ix(Choice::GroupOther);
        if self.flyout_held(window) {
            self.flyout.at = at;
        } else {
            self.flyout_by_key(true, at, "sort-options", window, cx);
        }
        if !self.close_sort_submenu(cx) {
            self.open_sort_submenu(true, cx);
        }
    }

    /// The pointer came onto a choice that opens the submenu (`want`) or one that doesn't: after
    /// the context menu's delay it opens or closes, so moving across to it over another choice
    /// doesn't close it (`explorer/menu/keys.rs`).
    fn hover_sort_row(&mut self, want: bool, cx: &mut Context<Self>) {
        let open = self.sort_options.submenu.is_some();
        if !self.sort_options.open || want == open {
            self.sort_options.hover = None;
            return;
        }
        self.sort_options.hover = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(super::menu::SUBMENU_DELAY)
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.sort_options.open {
                    this.show_sort_submenu(want.then_some(OpenSubmenu { keys: false }), cx);
                }
            });
        }));
    }

    /// What the pointer coming onto a choice does ([`Self::hover_sort_row`]).
    fn hovering(
        want: bool,
        cx: &mut Context<Self>,
    ) -> impl Fn(&bool, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |this, hovered: &bool, _, cx| {
            if *hovered {
                this.hover_sort_row(want, cx);
            }
        })
    }

    /// The choices the keyboard goes through: the submenu's while it is in one, else the
    /// flyout's.
    pub(super) fn sort_flyout_choices(&self, cx: &App) -> Vec<Choice> {
        let columns = self.sort_columns();
        if self.sort_options.submenu.is_some_and(|open| open.keys) {
            submenu_picks(&columns).map(GroupPick::choice).collect()
        } else {
            sort_choices(&columns, self.for_subfolders(cx).is_some())
        }
    }

    /// Where `choice` is among the flyout's own choices (not the box for the subfolders).
    fn sort_choice_ix(&self, choice: Choice) -> usize {
        sort_choices(&self.sort_columns(), false)
            .iter()
            .position(|c| *c == choice)
            .unwrap_or(0)
    }

    /// Whether `choice` is the one in use (for a check box: checked).
    fn sort_choice_on(&self, choice: Choice, cx: &App) -> bool {
        let grouping = self.group_choice();
        match choice {
            Choice::SortBy(column) => self.sort.column == column,
            Choice::SortOrder(ascending) => self.sort.ascending == ascending,
            Choice::FolderOrder(order) => self.folder_order() == order,
            Choice::GroupOff => !grouping.on,
            Choice::GroupBy(by) => grouping.on && grouping.by == by,
            Choice::GroupOther => grouping.on && grouping.by.is_some(),
            Choice::FoldersOwnGroup => grouping.folders_own,
            Choice::ForSubfolders => self.for_subfolders(cx) == Some(true),
            _ => false,
        }
    }

    /// Whether picking `choice` can change the list: folders as a group of their own only where the
    /// grouping would put them elsewhere (#1814). Greyed out otherwise.
    pub(super) fn sort_choice_usable(&self, choice: Choice) -> bool {
        choice != Choice::FoldersOwnGroup || self.group_choice().folders_own_counts(&self.sort)
    }

    /// Up or Down from choice `at` of `choices`: choices side by side are one row, entered on the
    /// one in use. Among the columns it goes straight up and down, and into them on the first of
    /// the row. The ends don't wrap round.
    pub(super) fn sort_flyout_step(
        &self,
        choices: &[Choice],
        at: usize,
        down: bool,
        cx: &App,
    ) -> usize {
        let here = side_by_side(choices, at);
        let other = |ix: &usize| here.is_none() || side_by_side(choices, *ix) != here;
        let to = if down {
            (at + 1..choices.len()).find(other)
        } else {
            (0..at).rev().find(other)
        };
        let Some(to) = to else {
            return at;
        };
        let entered = side_by_side(choices, to);
        let in_row = |ix: &usize| side_by_side(choices, *ix) == entered;
        match entered {
            None => to,
            Some(SideBySide::Columns(_)) => {
                let across = match here {
                    Some(SideBySide::Columns(_)) => at - row_start(choices, at),
                    _ => 0,
                };
                let first = row_start(choices, to);
                // The last row may have no column there.
                Some(first + across).filter(in_row).unwrap_or(first)
            }
            Some(_) => (0..choices.len())
                .find(|ix| in_row(ix) && self.sort_choice_on(choices[*ix], cx))
                .unwrap_or(to),
        }
    }

    /// Left or Right (`right`) on choice `at` of `choices`: between choices side by side, into the
    /// submenu from the last grouping, and out of it back there.
    pub(super) fn sort_flyout_sideways(
        &mut self,
        choices: &[Choice],
        at: usize,
        right: bool,
        cx: &mut Context<Self>,
    ) {
        if right && choices[at] == Choice::GroupOther {
            self.open_sort_submenu(true, cx);
            return;
        }
        let row = side_by_side(choices, at);
        let to = if right {
            Some(at + 1)
        } else {
            at.checked_sub(1)
        };
        let next = to.filter(|to| row.is_some() && side_by_side(choices, *to) == row);
        if let Some(to) = next {
            self.flyout.at = to;
            cx.notify();
        } else if !right {
            self.close_sort_submenu(cx);
        }
    }

    /// The keyboard moved to another of `choices`: a submenu the pointer opened closes as it
    /// moves on in the flyout, and the choice is scrolled into view.
    pub(super) fn sort_flyout_moved(&mut self, choices: &[Choice], cx: &mut Context<Self>) {
        let in_submenu = self.sort_options.submenu.is_some_and(|open| open.keys);
        if !in_submenu {
            self.close_sort_submenu(cx);
        }
        let Some(&choice) = choices.get(self.flyout.at) else {
            return;
        };
        let scroll = if in_submenu {
            &self.sort_options.submenu_scroll
        } else {
            &self.sort_options.scroll
        };
        scroll.scroll_to_item(child_at(choice));
    }

    /// A column picked in the flyout or the background menu: a plain click on its header (it
    /// starts in its own direction, further keys are dropped). The column already sorted by turns
    /// the other way, as in both of File Explorer's Sort menus.
    pub(super) fn pick_sort_column(&mut self, column: SortColumn, cx: &mut Context<Self>) {
        let sort = self.sort.toggled(column);
        self.set_sort(sort, cx);
    }

    /// Ascending or Descending picked: the primary key turns that way; any further keys stay, as
    /// with Shift+click on the primary header.
    pub(super) fn pick_sort_direction(&mut self, ascending: bool, cx: &mut Context<Self>) {
        if self.sort.ascending == ascending {
            return;
        }
        let sort = SortSpec {
            ascending,
            ..self.sort
        };
        self.set_sort(sort, cx);
    }

    /// The Sort button with the open flyout under it. Beside the sort icon, a small arrow shows
    /// the direction, as in the column headers.
    pub(super) fn render_sort_options(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.sort_options.open;
        // Up for ascending, as the header's arrow.
        let turn = if self.sort.ascending {
            -std::f32::consts::FRAC_PI_2
        } else {
            std::f32::consts::FRAC_PI_2
        };
        let arrow = svg()
            .path(Icon::ChevronRight.path())
            .size(theme::icon_sm())
            .flex_none()
            .text_color(if open {
                theme::text()
            } else {
                theme::text_subtle()
            })
            .with_transformation(gpui::Transformation::rotate(gpui::radians(turn)));
        let button = div()
            .id("sort-options")
            .debug_selector(|| "sort-options".to_owned())
            .a11y_button(t!("view.sort"))
            .a11y_open_close(open, cx.entity().downgrade(), |this, window, cx| {
                this.toggle_sort_options_by_key(window, cx);
            })
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(theme::s_2())
            .h(theme::h_ctl_sm())
            .px(theme::s_6())
            .rounded(theme::r_8())
            .cursor_pointer()
            .when(open, |d| d.bg(theme::wash_strong()))
            .when(!open, |d| d.hover(|s| s.bg(theme::wash())))
            .child(
                svg()
                    .path(Icon::Sort.path())
                    .size(theme::icon())
                    .flex_none()
                    .text_color(if open {
                        theme::text()
                    } else {
                        theme::text_subtle()
                    }),
            )
            .child(arrow)
            // Opens on press, like a menu; the scrim closes it again.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.toggle_sort_options(cx);
                    this.flyout_return("sort-options", window, cx);
                }),
            )
            .toolbar_menu("sort-options", {
                let this = cx.entity().downgrade();
                move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.toggle_sort_options_by_key(window, cx));
                }
            })
            .when(!open, |d| d.tooltip_below(t!("view.sort")));
        let mut root = div().relative().flex_none().child(button);
        if open {
            let viewport = window.viewport_size();
            let scrim = deferred(
                anchored().position(point(px(0.), px(0.))).child(
                    div()
                        .id("sort-options-scrim")
                        .w(viewport.width)
                        .h(viewport.height)
                        .occlude()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.close_sort_options(cx);
                                this.flyout_return("sort-options", window, cx);
                            }),
                        ),
                ),
            )
            .with_priority(1);
            let panel = crate::motion::appear(
                div().child(self.sort_options_panel(window, cx)),
                "sort-options-appear",
                0.,
                -crate::motion::NUDGE,
            );
            root = root.child(scrim).child(Self::view_options_flyout(panel));
        } else if let Some(ghost) = &self.sort_options.closing {
            let panel = crate::motion::leave(
                div().child(self.sort_options_panel(window, cx)),
                ghost.id("sort-options-leave"),
                0.,
                -crate::motion::NUDGE,
            );
            root = root.child(Self::view_options_flyout(panel));
        }
        root.into_any_element()
    }

    /// The flyout, and its submenu when one is open. They are one dialog for screen readers, which
    /// has the keys while the flyout has the keyboard.
    fn sort_options_panel(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let offered = self.sort_columns();
        let subfolders = self.for_subfolders(cx).is_some();
        let choices = sort_choices(&offered, subfolders);
        let submenu = self.sort_options.submenu;
        // With the keyboard in the submenu, it is on none of the flyout's own rows.
        let keys_here = submenu.is_none_or(|open| !open.keys);
        let mark = |choice: Choice| {
            if keys_here {
                self.flyout_mark(choices.iter().position(|c| *c == choice), window)
            } else {
                (false, false)
            }
        };
        let width = flyout_width(&offered, window);
        let room = width - around_rows();
        // Where each is among them: `child_at`.
        let mut rows: Vec<AnyElement> = Vec::with_capacity(8);
        rows.push(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::s_8())
                .child(
                    heading("sort-heading", t!("settings.sort_by"))
                        .flex_1()
                        .ml(theme::s_8()),
                )
                .child(self.direction_buttons(&mark, cx))
                .into_any_element(),
        );
        let cells = offered.iter().copied().map(ChoiceRow::column);
        rows.push(
            self.column_track("sort-columns", cells, room, &mark, window, cx)
                .a11y(gpui::Role::Group, t!("settings.sort_by"))
                .on_hover(Self::hovering(false, cx))
                .into_any_element(),
        );
        // Where the segment that opens the submenu is drawn, for the submenu to open level with it.
        let opener = Rc::new(Cell::new(Bounds::default()));
        rows.push(over_track(heading("group-heading", t!("menu.group_by"))));
        rows.push(self.group_buttons(room, &mark, &opener, window, cx));
        rows.push(over_track(heading(
            "folders-heading",
            t!("settings.folders"),
        )));
        rows.push(self.folder_order_buttons(&mark, cx));
        if subfolders {
            rows.push(separator().into_any_element());
            let mark = mark(Choice::ForSubfolders);
            let row = self.box_row(ChoiceRow::for_subfolders(), mark, room, window, cx);
            rows.push(row.on_hover(Self::hovering(false, cx)).into_any_element());
        }
        let drawn_at = Rc::new(Cell::new(Bounds::default()));
        let flyout = surface(
            "sort-flyout",
            width,
            &self.sort_options.scroll,
            rows,
            window,
        )
        .child(record_bounds(&drawn_at));
        let submenu = submenu
            .map(|open| self.render_sort_submenu(open, &offered, (drawn_at, opener), window, cx));
        div()
            .id("sort-options-panel")
            .a11y(gpui::Role::Dialog, t!("view.sort"))
            .map(|d| self.flyout_keys(self.sort_options.open, d, window, cx))
            .relative()
            .child(flyout)
            .children(submenu)
    }

    /// The columns, two in a row in one track as wide as `room`, the one in use raised as in the
    /// other tracks, and in bold: to sort by in the flyout, to group by in its submenu. A name too
    /// long for its half ends in "…" and shows whole in a tooltip.
    fn column_track(
        &self,
        id: &'static str,
        columns: impl Iterator<Item = ChoiceRow>,
        room: Pixels,
        mark: &dyn Fn(Choice) -> Mark,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        // Each has half the track, less its padding, the gap between them and their own padding.
        let text_room = (room - theme::s_2() * 3.) * 0.5 - theme::s_8() * 2.;
        let cell = |column: ChoiceRow| {
            let ChoiceRow {
                id,
                selector,
                label,
                choice,
            } = column;
            let on = self.sort_choice_on(choice, cx);
            let weight = if on {
                theme::FW_STRONG
            } else {
                theme::fw_text()
            };
            let cut =
                super::details::text_width(window, &label, theme::fs_13(), weight) > text_room;
            let tip = cut.then(|| label.to_string());
            super::viewopts::text_segment(
                (id, selector, label),
                on,
                mark(choice),
                theme::h_ctl_sm(),
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.pick_choice(choice, window, cx);
                }),
            )
            .justify_start()
            .px(theme::s_8())
            .text_size(theme::fs_13())
            .text_color(theme::text())
            .font_weight(weight)
            .when(on, |d| d.bg(theme::segment_thumb_on_overlay()))
            .when_some(tip, |d, tip| d.tooltip(crate::workspace::tooltip(tip)))
        };
        let mut cells = columns.map(cell).peekable();
        let mut rows: Vec<Div> = Vec::new();
        while cells.peek().is_some() {
            let row: Vec<_> = cells.by_ref().take(ACROSS).collect();
            // One alone in the last row stays as wide as the others.
            let empty = (row.len()..ACROSS).map(|_| div().flex_1());
            rows.push(div().flex().gap(theme::s_2()).children(row).children(empty));
        }
        wide_track(id).flex_col().children(rows)
    }

    /// A check box in the flyout or the submenu: folders as a group of their own, and the
    /// subfolders. `(claim, ring)`: the keyboard is on it (see `explorer/toolbar.rs`). A name that
    /// doesn't fit in `room` with the box ends in "…" and shows whole in a tooltip. One that would
    /// change nothing is grey ([`Self::sort_choice_usable`]).
    fn box_row(
        &self,
        row: ChoiceRow,
        (claim, ring): Mark,
        room: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ChoiceRow {
            id,
            selector,
            label,
            choice,
        } = row;
        let checked = self.sort_choice_on(choice, cx);
        let usable = self.sort_choice_usable(choice);
        let cut = box_width(&label, window) > room;
        let label = label.into_owned();
        // What the subfolders get is more than this flyout shows.
        let tip = if choice == Choice::ForSubfolders {
            Some(t!("sort.subfolders_desc").into_owned())
        } else {
            cut.then(|| label.clone())
        };
        let group = gpui::SharedString::from(selector.clone());
        let check_id = format!("{selector}-check");
        let text_id = format!("{selector}-text");
        let check = crate::components::check_box(checked.into(), usable.then(|| group.clone()));
        div()
            .id(id)
            .debug_selector(move || selector)
            .a11y(gpui::Role::CheckBox, label.clone())
            .aria_toggled(crate::a11y::toggled(checked))
            .a11y_disabled(!usable)
            .when(
                claim,
                gpui::StatefulInteractiveElement::aria_active_descendant,
            )
            .when(ring, |d| d.shadow(crate::theme::focus_ring()))
            .when_some(tip, |d, tip| d.tooltip(crate::workspace::tooltip(tip)))
            .group(group)
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_8())
            // A menu row's height and corners: the flyout's choices are rows of a short list.
            .h(theme::h_ctl_md())
            .px(theme::s_8())
            .rounded(theme::r_8())
            .when(!usable, |d| d.text_color(theme::text_disabled()))
            .child(
                div()
                    .debug_selector(move || check_id)
                    .flex_none()
                    .child(check),
            )
            .child(
                div()
                    .debug_selector(move || text_id)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(label),
            )
            .when(usable, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(theme::wash()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.pick_choice(choice, window, cx);
                    }))
            })
    }

    /// Ascending and Descending: an arrow up and one down, side by side at the end of the first
    /// heading; a tooltip and screen readers have their names.
    fn direction_buttons(
        &self,
        mark: &dyn Fn(Choice) -> Mark,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let buttons = [true, false].map(|ascending| {
            let (key, label, turn) = if ascending {
                ("sort-ascending", t!("settings.ascending"), 0.)
            } else {
                (
                    "sort-descending",
                    t!("settings.descending"),
                    std::f32::consts::PI,
                )
            };
            let choice = Choice::SortOrder(ascending);
            let on = self.sort_choice_on(choice, cx);
            let (claim, ring) = mark(choice);
            div()
                .id(key)
                .debug_selector(move || key.to_owned())
                .a11y(gpui::Role::RadioButton, label.clone())
                .aria_toggled(crate::a11y::toggled(on))
                .when(
                    claim,
                    gpui::StatefulInteractiveElement::aria_active_descendant,
                )
                .flex()
                .items_center()
                .justify_center()
                .h(theme::h_ctl_xs())
                .px(theme::s_8())
                .cursor_pointer()
                .map(|d| crate::components::segment(d, on, theme::text_muted()))
                .when(on, |d| d.bg(theme::segment_thumb_on_overlay()))
                .when(ring, |d| d.shadow(crate::theme::focus_ring()))
                .child(
                    svg()
                        .path(Icon::ArrowUp.path())
                        .size(theme::icon_sm())
                        .flex_none()
                        .text_color(if on {
                            theme::text()
                        } else {
                            theme::text_subtle()
                        })
                        .with_transformation(gpui::Transformation::rotate(gpui::radians(turn))),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.pick_choice(choice, window, cx);
                }))
                .on_hover(Self::hovering(false, cx))
                .tooltip(crate::workspace::tooltip(label.into_owned()))
        });
        track("sort-direction")
            .a11y(gpui::Role::Group, t!("settings.sort_direction"))
            .mr(theme::s_8())
            .children(buttons)
            .into_any_element()
    }

    /// The groupings side by side: not grouped, by the sort's column, and "Other", which shows the
    /// column grouped by when it is another and opens the submenu of them. Each is as wide as its
    /// name asks for in the track's `room`; where they don't all fit they end in "…" and show
    /// whole in a tooltip. `opener`: where "Other" is drawn while its submenu is open.
    fn group_buttons(
        &self,
        room: Pixels,
        mark: &dyn Fn(Choice) -> Mark,
        opener: &Rc<Cell<Bounds<Pixels>>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let grouping = self.group_choice();
        let (off, by_sort) = (GroupPick::Off.label(), GroupPick::BySort.label());
        let other = match grouping.by {
            Some(column) if grouping.on => column_label(column),
            _ => t!("menu.group_other"),
        };
        let cut = segments_width(&[&off, &by_sort, &other], true, window) > room;
        let tip = |label: &str| cut.then(|| label.to_owned());
        let named = [
            (off, "group-off", Choice::GroupOff),
            (by_sort, "group-by-sort", Choice::GroupBy(None)),
        ]
        .map(|(label, selector, choice)| {
            let tip = tip(&label);
            let on = self.sort_choice_on(choice, cx);
            super::viewopts::text_segment(
                (selector.into(), selector.to_owned(), label),
                on,
                mark(choice),
                theme::h_ctl_sm(),
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.pick_choice(choice, window, cx);
                }),
            )
            .flex_auto()
            .px(theme::s_8())
            .when(on, |d| d.bg(theme::segment_thumb_on_overlay()))
            .on_hover(Self::hovering(false, cx))
            .when_some(tip, |d, tip| d.tooltip(crate::workspace::tooltip(tip)))
        });
        let open = self.sort_options.submenu.is_some();
        let on = self.sort_choice_on(Choice::GroupOther, cx);
        let turn = if open && self.sort_options.opens_left.get() {
            std::f32::consts::PI
        } else {
            0.
        };
        let tip = tip(&other);
        let other = super::viewopts::text_segment(
            ("group-other".into(), "group-other".to_owned(), other),
            on,
            mark(Choice::GroupOther),
            theme::h_ctl_sm(),
            cx.listener(|this, _: &ClickEvent, _, cx| this.open_sort_submenu(false, cx)),
        )
        .a11y_open_close(open, cx.entity().downgrade(), |this, window, cx| {
            this.toggle_sort_submenu_by_key(window, cx);
        })
        .flex_auto()
        .relative()
        .gap(theme::s_2())
        .px(theme::s_8())
        // Lit while its submenu is open, as a menu's row is.
        .when(open && !on, |d| d.bg(theme::wash_strong()))
        .when(on, |d| d.bg(theme::segment_thumb_on_overlay()))
        .on_hover(Self::hovering(true, cx))
        .when_some(tip, |d, tip| d.tooltip(crate::workspace::tooltip(tip)))
        .when(open, |d| d.child(record_bounds(opener)))
        .child(
            svg()
                .path(Icon::ChevronRight.path())
                .size(theme::icon_sm())
                .flex_none()
                .text_color(theme::text_subtle())
                .with_transformation(gpui::Transformation::rotate(gpui::radians(turn))),
        );
        wide_track("group-by")
            .a11y(gpui::Role::Group, t!("menu.group_by"))
            .children(named)
            .child(other)
            .into_any_element()
    }

    /// Where folders go, side by side in a word or two each; a tooltip has the name in full, as
    /// Settings gives it.
    fn folder_order_buttons(
        &self,
        mark: &dyn Fn(Choice) -> Mark,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let buttons = FOLDER_ORDERS.map(|order| {
            let choice = Choice::FolderOrder(order);
            let on = self.sort_choice_on(choice, cx);
            super::viewopts::text_segment(
                (
                    ("folder-order", order as usize).into(),
                    format!("folder-order-{}", folder_order_key(order)),
                    folder_order_short(order),
                ),
                on,
                mark(choice),
                theme::h_ctl_sm(),
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.pick_choice(choice, window, cx);
                }),
            )
            .flex_auto()
            .px(theme::s_8())
            .when(on, |d| d.bg(theme::segment_thumb_on_overlay()))
            .on_hover(Self::hovering(false, cx))
            .tooltip(crate::workspace::tooltip(
                folder_order_label(order).into_owned(),
            ))
        });
        wide_track("folder-order")
            .a11y(gpui::Role::Group, t!("settings.folders"))
            .children(buttons)
            .into_any_element()
    }

    /// The open submenu, level with the segment that opens it (`opener`), on the side of the
    /// flyout (`flyout`) that has room: the columns in a track as the flyout's, and the box for
    /// folders apart. Placed as it is drawn, once its size and that segment's place are known.
    fn render_sort_submenu(
        &self,
        open: OpenSubmenu,
        offered: &[SortColumn],
        (flyout, opener): DrawnAt,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let choices: Vec<Choice> = submenu_picks(offered).map(GroupPick::choice).collect();
        let mark = |choice: Choice| {
            if open.keys {
                self.flyout_mark(choices.iter().position(|c| *c == choice), window)
            } else {
                (false, false)
            }
        };
        let own = ChoiceRow::group(GroupPick::FoldersOwn);
        let widest = columns_width(offered, window).max(box_width(&own.label, window));
        let width = (around_rows() + widest).clamp(
            theme::width_for_text(SUBMENU_W.0),
            theme::width_for_text(SUBMENU_W.1),
        );
        let room = width - around_rows();
        let cells = offered
            .iter()
            .map(|column| ChoiceRow::group(GroupPick::By(*column)));
        // Where each is among them: `child_at`.
        let rows: Vec<AnyElement> = vec![
            self.column_track("group-columns", cells, room, &mark, window, cx)
                .into_any_element(),
            separator().into_any_element(),
            // A switch beside the choices.
            self.box_row(own, mark(Choice::FoldersOwnGroup), room, window, cx)
                .into_any_element(),
        ];
        let panel = surface(
            "sort-submenu",
            width,
            &self.sort_options.submenu_scroll,
            rows,
            window,
        )
        .a11y(gpui::Role::Group, t!("menu.group_by"))
        .on_hover(cx.listener(|this, hovered: &bool, _, _| {
            // The pointer made it into the submenu: what it crossed on the way doesn't close it.
            if *hovered {
                this.sort_options.hover = None;
            }
        }));
        let panel = if self.sort_options.open {
            panel
                .with_animation(
                    "sort-submenu-in",
                    crate::motion::menu_enter(),
                    crate::motion::fade_in,
                )
                .into_any_element()
        } else {
            // Fading out with the flyout, which `motion::leave` covers but not this.
            crate::motion::inert(panel)
        };
        beside(
            panel,
            (flyout, opener),
            Rc::clone(&self.sort_options.opens_left),
        )
    }
}

/// Where the flyout and the segment the submenu opens from were drawn, as the last frame laid them
/// out.
type DrawnAt = (Rc<Cell<Bounds<Pixels>>>, Rc<Cell<Bounds<Pixels>>>);

/// `panel`, the submenu, placed as it is drawn: beside the panel at `flyout` on the side with room
/// (`crate::popup::place_in_window`, as a context menu's submenu goes), its first row level with
/// the segment at `opener`, inside the window. Whether it went to the left goes to `opens_left`.
fn beside(panel: AnyElement, (flyout, opener): DrawnAt, opens_left: Rc<Cell<bool>>) -> AnyElement {
    canvas(
        move |_, window, cx| {
            let mut panel = panel;
            let viewport = window.viewport_size();
            let size = panel.layout_as_root(
                gpui::size(
                    AvailableSpace::Definite(viewport.width),
                    AvailableSpace::Definite(viewport.height),
                ),
                window,
                cx,
            );
            let room = Bounds::new(gpui::Point::default(), viewport).inset(theme::s_8());
            // The middle of its first row, below its padding and the track's edge, on the middle
            // of the segment.
            let above = theme::s_8() + theme::s_2() * 2. + theme::h_ctl_sm() * 0.5;
            let top = opener.get().center().y - above;
            let (at, left) = crate::popup::place_in_window(flyout.get(), top, size, room);
            if opens_left.replace(left) != left {
                // The chevron turns the next frame.
                window.request_animation_frame();
            }
            panel.prepaint_at(at, window, cx);
            panel
        },
        |_, mut panel, window, cx| panel.paint(window, cx),
    )
    .absolute()
    .into_any_element()
}

/// A panel of the flyout or of its submenu, `width` wide. Its rows scroll in `scroll` in a window
/// too low for them.
fn surface(
    id: &'static str,
    width: Pixels,
    scroll: &ScrollHandle,
    rows: Vec<AnyElement>,
    window: &Window,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .occlude()
        .relative()
        .w(width)
        .max_h(window.viewport_size().height - theme::s_8() * 2.)
        .p(theme::s_8())
        .flex()
        .flex_col()
        .rounded(theme::r_12())
        .bg(theme::overlay())
        .shadow(theme::elev_3())
        .text_size(theme::fs_14())
        .text_color(theme::text())
        .child(
            div()
                .id("rows")
                .min_h_0()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .overflow_y_scroll()
                .track_scroll(scroll)
                .children(rows),
        )
}

/// Sets `at` to where its parent is drawn, as it is drawn.
fn record_bounds(at: &Rc<Cell<Bounds<Pixels>>>) -> impl IntoElement + use<> {
    let at = Rc::clone(at);
    canvas(move |bounds, _, _| at.set(bounds), |_, (), _, _| {})
        .absolute()
        .top_0()
        .left_0()
        .size_full()
}

/// A track for choices.
fn track(id: &'static str) -> Stateful<Div> {
    crate::components::Segmented::new()
        .into_div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex_none()
}

/// A track from one edge of the flyout's rows to the other.
fn wide_track(id: &'static str) -> Stateful<Div> {
    track(id).mx(theme::s_8()).mt(theme::s_2())
}

/// Places a heading over the track it names.
fn over_track(heading: Div) -> AnyElement {
    heading
        .flex_none()
        .mx(theme::s_8())
        .pt(theme::s_8())
        .into_any_element()
}

/// A heading of the flyout.
fn heading(id: &'static str, text: Cow<'static, str>) -> Div {
    div()
        .debug_selector(move || id.to_owned())
        .min_w_0()
        .truncate()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(text.into_owned())
}

/// A hairline between the flyout's sections.
fn separator() -> Div {
    div()
        .flex_none()
        .my(theme::s_4())
        .h(px(1.))
        .bg(theme::line())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The flyout's groupings and its submenu's, in the keyboard's order, are the "Group by" list
    /// that Settings' default grouping offers (#1748, #1749): one list for both.
    #[test]
    fn the_flyout_and_settings_share_the_group_by_list() {
        let picks = group_picks(&SORT_COLUMNS);
        assert_eq!(picks.len(), SORT_COLUMNS.len() + 3);
        let grouping: Vec<Choice> = sort_choices(&SORT_COLUMNS, true)
            .into_iter()
            .filter(|c| matches!(c, Choice::GroupOff | Choice::GroupBy(_)))
            .chain(submenu_picks(&SORT_COLUMNS).map(GroupPick::choice))
            .collect();
        assert!(
            grouping
                .iter()
                .copied()
                .eq(picks.iter().map(|pick| pick.choice())),
            "the same entries in the same order"
        );
    }

    /// Each choice's track or row is the child of the scroll area that the keyboard scrolls into
    /// view: counted past the headings and the lines.
    #[test]
    fn the_keyboard_scrolls_to_the_row_it_is_on() {
        let columns = [SortColumn::Name, SortColumn::Size];
        let children =
            |choices: Vec<Choice>| -> Vec<usize> { choices.into_iter().map(child_at).collect() };
        // Heading with the directions, the columns, heading, the groupings, heading, where
        // folders go, a line, the subfolders.
        assert_eq!(
            children(sort_choices(&columns, true)),
            [0, 0, 1, 1, 3, 3, 3, 5, 5, 5, 7]
        );
        // The columns, a line, folders apart.
        assert_eq!(
            children(submenu_picks(&columns).map(GroupPick::choice).collect()),
            [0, 0, 2]
        );
    }

    /// The columns are rows of two for the keyboard, the last with one when they are odd, and the
    /// choices around them are rows of their own.
    #[test]
    fn the_columns_are_rows_of_two() {
        let choices = sort_choices(&SORT_COLUMNS[..3], false);
        let starts: Vec<usize> = (0..choices.len())
            .map(|at| row_start(&choices, at))
            .collect();
        assert_eq!(starts, [0, 0, 2, 2, 4, 5, 5, 5, 8, 8, 8]);
    }
}
