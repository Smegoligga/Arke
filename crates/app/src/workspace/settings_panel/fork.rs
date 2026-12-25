//! Fork satellite module for Settings: the "New" badge beside the settings this fork adds to
//! upstream Arke, and the "Fork features" page, which lists what it adds in a line each, with a
//! button to the setting where there is one. A new fork setting goes in [`SETTINGS`] and, when it
//! is a feature of its own, a new line goes in [`FEATURES`]; the README's table says the same.

use std::cell::Cell;

use gpui::{AnyElement, ClickEvent, Context, SharedString, div, prelude::*};
use rust_i18n::t;

use super::registry;
use super::rows::{card, group_with, text_button};
use super::search;
use super::{Page, SettingsPanel};
use crate::assets::Icon;
use crate::components::Badge;
use crate::theme;

/// The page's name.
pub(super) const TITLE: &str = "fork.title";

/// The rows (`registry.rs`, by key) of settings upstream doesn't have.
const SETTINGS: &[&str] = &[
    "row-gap",
    "hide-grid-names",
    "row-stripes",
    "sidebar-tags",
    "sidebar-collections",
    "sidebar-tools",
    "paste-text",
    "file-dialogs",
    "dialog-show-sidebar",
    "dialog-show-tabs",
    "dialog-full-toolbar",
    "dialog-preview-pane",
    "dialog-excluded",
    "dialog-admin-apps",
    "sync-catalog-ads",
    "preview-plugins",
];

/// A line of the page.
struct Feature {
    icon: Icon,
    /// Its name and what it does (locale keys).
    title: &'static str,
    desc: &'static str,
    /// The row of its setting (`registry.rs`, by key).
    setting: Option<&'static str>,
    /// Only Windows has it.
    windows: bool,
}

impl Feature {
    const fn new(icon: Icon, title: &'static str, desc: &'static str) -> Self {
        Self {
            icon,
            title,
            desc,
            setting: None,
            windows: false,
        }
    }

    const fn setting(mut self, key: &'static str) -> Self {
        self.setting = Some(key);
        self
    }

    const fn windows(mut self) -> Self {
        self.windows = true;
        self
    }
}

/// What the fork adds, the features used most first.
static FEATURES: &[Feature] = &[
    Feature::new(Icon::Open, "settings.dialogs", "settings.dialogs_desc")
        .setting("file-dialogs")
        .windows(),
    Feature::new(Icon::Font, "fork.type_select", "fork.type_select_desc").windows(),
    Feature::new(Icon::Rename, "fork.name_offers", "fork.name_offers_desc").windows(),
    Feature::new(Icon::Search, "fork.side_search", "fork.side_search_desc"),
    Feature::new(Icon::Density, "fork.row_gap", "fork.row_gap_desc").setting("row-gap"),
    Feature::new(Icon::Paste, "fork.paste_text", "fork.paste_text_desc").setting("paste-text"),
    Feature::new(Icon::EyeOff, "fork.side_hide", "fork.side_hide_desc").setting("sidebar-tags"),
    Feature::new(Icon::Update, "fork.replace", "fork.replace_desc").windows(),
    Feature::new(Icon::Pin, "fork.tags", "fork.tags_desc").setting("sync-catalog-ads"),
    Feature::new(Icon::Shelf, "catalog.collections", "fork.collections_desc"),
    Feature::new(Icon::Accent, "fork.inspector", "fork.inspector_desc"),
    Feature::new(
        Icon::Preview,
        "preview_plugins.title",
        "preview_plugins.desc",
    )
    .setting("preview-plugins"),
    Feature::new(Icon::Copy, "dedup.title", "fork.dedup_desc"),
    Feature::new(Icon::Drive, "offline.drives", "fork.offline_desc"),
    Feature::new(Icon::Info, "disk_usage.title", "fork.disk_usage_desc"),
    Feature::new(Icon::ViewList, "view.flat_view", "view.flat_view_desc"),
    Feature::new(
        Icon::ViewGrid,
        "view.hide_grid_names",
        "view.hide_grid_names_desc",
    )
    .setting("hide-grid-names"),
    Feature::new(Icon::ViewList, "view.row_stripes", "view.row_stripes_desc")
        .setting("row-stripes"),
    Feature::new(Icon::Lock, "locks.title", "fork.locks_desc").windows(),
    Feature::new(Icon::Paste, "paste_special.menu", "fork.paste_special_desc").windows(),
    Feature::new(Icon::NetDrive, "network_page.browse_lan", "fork.lan_desc"),
    Feature::new(Icon::Menu, "fork.logo_menu", "fork.logo_menu_desc"),
];

thread_local! {
    /// The row being drawn is one of [`SETTINGS`] and its name has no badge yet. Set and taken
    /// within one draw, as the row's "↺" is (`reset.rs`).
    static BADGE: Cell<bool> = const { Cell::new(false) };
}

/// The row `key` is drawn next.
pub(super) fn begin(key: &str) {
    BADGE.set(SETTINGS.contains(&key));
}

/// The row is drawn.
pub(super) fn end() {
    BADGE.set(false);
}

/// A row's name, with "New" after it when it is a setting this fork adds.
pub(super) fn with_badge(title: SharedString) -> AnyElement {
    if !BADGE.replace(false) {
        return title.into_any_element();
    }
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(theme::s_8())
        .child(div().min_w_0().child(title))
        .child(
            div()
                .debug_selector(|| "fork-new".to_owned())
                .flex_none()
                .child(Badge::new(t!("fork.new").into_owned())),
        )
        .into_any_element()
}

/// The page: [`FEATURES`] in one box.
pub(super) fn features(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let searching = search::collecting();
    let rows = FEATURES
        .iter()
        .filter(|f| cfg!(windows) || !f.windows)
        // While searching, a feature with a setting is found as the setting itself.
        .filter(|f| !searching || f.setting.is_none())
        .map(|f| {
            // A setting that isn't shown on this PC has nothing to jump to.
            let row = f
                .setting
                .and_then(registry::find)
                .filter(|r| r.shown.is_none_or(|shown| shown(p)));
            let control = row.map_or_else(
                || div().into_any_element(),
                |row| {
                    text_button(
                        row.key,
                        t!("fork.show_setting"),
                        cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.show_setting(row, window, cx);
                        }),
                    )
                },
            );
            card(f.icon, t!(f.title), Some(t!(f.desc)), control)
        })
        .collect();
    group_with(None, Some(t!("fork.intro")), rows)
}

impl SettingsPanel {
    /// Goes to a setting's page, its row scrolled into view and lit as a search hit is.
    fn show_setting(
        &mut self,
        row: &'static registry::Row,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let hit = search::Row {
            page: row.page.ix(),
            title: t!(row.title).into_owned().into(),
            desc: None,
            keywords: &[],
            whole_page: false,
        };
        self.go_to(&hit, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row renamed or removed in the table would lose its badge or its button silently.
    #[test]
    fn every_setting_named_here_is_a_row() {
        for key in SETTINGS
            .iter()
            .copied()
            .chain(FEATURES.iter().filter_map(|f| f.setting))
        {
            assert!(registry::find(key).is_some(), "{key}");
        }
    }

    #[test]
    fn every_feature_with_a_setting_is_marked_new() {
        for key in FEATURES.iter().filter_map(|f| f.setting) {
            assert!(SETTINGS.contains(&key), "{key}");
        }
    }
}
