//! The rows about how Arke starts and runs: starting with Windows, the tray and staying in the
//! background (General), where a new window opens and the single window (Tabs and windows), and
//! opening folders in place of File Explorer, Win+E and the Start menu (Integration). A portable
//! copy writes nothing outside its folder, so what would is dimmed there (#345).

use std::borrow::Cow;

use gpui::{AnyElement, App, ClickEvent, Context, Entity, Window, div, prelude::*};
use rust_i18n::t;

use super::rows::{card, choice, icon_col, needs, set, sub_row, sub_row_with, switch};
use super::{Page, SettingsPanel};
use crate::assets::Icon;
use crate::components::{Button, IconButton, IconButtonSize, field};
use crate::settings::{SettingsStore, StartLocation};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

/// The locale keys of the start at login row and the application menu row: each system's own
/// words ("Windows sign-in" and "Start menu" are not what Linux calls them).
pub(in crate::workspace) const AUTOSTART_TITLE: &str = if cfg!(windows) {
    "settings.autostart"
} else {
    "settings.autostart_linux"
};
pub(in crate::workspace) const START_MENU_TITLE: &str = if cfg!(windows) {
    "settings.start_menu"
} else {
    "settings.start_menu_linux"
};

/// `row`, dimmed in a portable copy.
fn unless_portable(row: AnyElement) -> AnyElement {
    needs(!crate::paths::is_portable(), row)
}

pub(super) fn autostart(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    unless_portable(card(
        Icon::Bolt,
        t!(AUTOSTART_TITLE),
        Some(t!("settings.autostart_desc")),
        switch("autostart", p.s.autostart, |st| {
            st.autostart = !st.autostart;
        }),
    ))
}

pub(super) fn tray_icon(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Tray,
        t!("settings.tray"),
        // A desktop with no place for the icon says so, instead of a switch that shows nothing.
        (p.s.tray_icon && !crate::platform::tray::available()).then(|| t!("settings.tray_missing")),
        switch("tray-icon", p.s.tray_icon, |st| {
            st.tray_icon = !st.tray_icon;
        }),
    )
}

pub(super) fn keep_running(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    // Run as administrator or another account alone, this copy never stays in the background
    // (#1118): said, so the switch doesn't seem to do nothing.
    let alone = cx.has_global::<crate::explorer::AdminAlone>();
    card(
        Icon::Power,
        t!("settings.keep_running"),
        // Said before it happens, while it would (#34).
        Some(if alone {
            t!("settings.keep_running_alone")
        } else if p.s.open_folders_in_arke {
            t!("settings.keep_running_takeover")
        } else {
            t!("settings.keep_running_desc")
        }),
        switch("keep-running", p.s.keep_running, |st| {
            st.keep_running = !st.keep_running;
            // Taking over Explorer only works while Arke stays in the background.
            if !st.keep_running {
                st.open_folders_in_arke = false;
            }
        }),
    )
}

/// Where a new window opens.
pub(super) fn start_options() -> [(StartLocation, Cow<'static, str>); 4] {
    [
        (StartLocation::HomePage, t!("home.title")),
        (StartLocation::Home, t!("settings.start_home")),
        (StartLocation::LastFolder, t!("settings.start_last")),
        (StartLocation::LastSession, t!("settings.start_session")),
    ]
}

pub(super) fn start_location(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::WindowStart,
        t!("settings.start"),
        None,
        choice(
            "start",
            &start_options(),
            p.s.start_location,
            |st, v| st.start_location = v,
            p.ui,
        ),
    )
}

pub(super) fn single_window(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Window,
        t!("settings.single_window"),
        Some(t!("settings.single_window_desc")),
        switch("single-window", p.s.single_window, |st| {
            st.single_window = !st.single_window;
        }),
    )
}

/// "Open folders in Arke". While it is on but programs running as administrator still open File
/// Explorer (the approval to register Arke for them was declined, or the setting was on before
/// Arke asked), a line under it says so, with "Fix" to ask again (#451, #629).
pub(super) fn takeover(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let on = p.s.open_folders_in_arke;
    let row = card(
        Icon::Folder,
        t!("settings.takeover"),
        Some(t!("settings.takeover_desc")),
        switch("takeover", on, |st| {
            st.open_folders_in_arke = !st.open_folders_in_arke;
            if st.open_folders_in_arke {
                st.keep_running = true;
            }
        }),
    );
    unless_portable(admin_line(row, on, cx))
}

/// `row` with the line about programs running as administrator under it, while it applies.
fn admin_line(row: AnyElement, on: bool, cx: &App) -> AnyElement {
    let status = crate::platform::takeover::admin_programs_status(cx);
    if !status.shows_line(on) {
        return row;
    }
    let fix = crate::components::Button::new(
        "takeover-admin-fix",
        t!("settings.takeover_admin_fix").to_string(),
    )
    .uac_shield()
    .in_row()
    .key_stop()
    .disabled(status.busy)
    .on_click(|_, _, cx| crate::platform::takeover::fix_admin_programs(cx))
    .into_any_element();
    div()
        .flex()
        .flex_col()
        .child(row)
        .child(sub_row(t!("settings.takeover_admin"), fix))
        .into_any_element()
}

/// Win+E too: a line of "Open folders in Arke", which it turns on.
pub(super) fn win_e(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    unless_portable(sub_row_with(
        t!("settings.win_e"),
        Some(t!("settings.win_e_desc")),
        // Off while Arke doesn't open folders, whatever was chosen before: it does nothing then
        // (#34). The choice is kept for when folders open in Arke again.
        switch(
            "win-e",
            p.s.win_e_opens_arke && p.s.open_folders_in_arke,
            |st| {
                st.win_e_opens_arke = !(st.win_e_opens_arke && st.open_folders_in_arke);
                // Only means something while Arke opens folders.
                if st.win_e_opens_arke {
                    st.open_folders_in_arke = true;
                    st.keep_running = true;
                }
            },
        ),
    ))
}

/// The Start menu shortcut; not shown for an installed copy, whose installer made one.
pub(super) fn start_menu(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    unless_portable(card(
        Icon::WindowStart,
        t!(START_MENU_TITLE),
        None,
        switch("start-menu", p.s.start_menu, |st| {
            st.start_menu = !st.start_menu;
            st.start_menu_offered = true;
        }),
    ))
}

/// "Use Arke for Open and Save dialogs": registers the per-user `arke_dialog.dll` proxy for
/// Windows' `IFileOpenDialog` / `IFileSaveDialog`.
pub(super) fn file_dialogs(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    let available = crate::platform::dialog::dll_available();
    let desc = if available {
        t!("settings.dialogs_desc")
    } else {
        t!("settings.dialogs_missing_dll")
    };
    unless_portable(card(
        Icon::Open,
        t!("settings.dialogs"),
        Some(desc),
        switch("file-dialogs", p.s.replace_file_dialogs, |st| {
            st.replace_file_dialogs = !st.replace_file_dialogs;
        }),
    ))
}

/// Dialog UI toggle: navigation sidebar.
pub(super) fn dialog_show_sidebar(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    unless_portable(sub_row_with(
        t!("settings.dialogs_show_sidebar"),
        Some(t!("settings.dialogs_show_sidebar_desc")),
        switch("dialog-show-sidebar", p.s.dialog_show_sidebar, |st| {
            st.dialog_show_sidebar = !st.dialog_show_sidebar;
        }),
    ))
}

/// Dialog UI toggle: horizontal folder tab strip.
pub(super) fn dialog_show_tabs(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    unless_portable(sub_row_with(
        t!("settings.dialogs_show_tabs"),
        Some(t!("settings.dialogs_show_tabs_desc")),
        switch("dialog-show-tabs", p.s.dialog_show_tabs, |st| {
            st.dialog_show_tabs = !st.dialog_show_tabs;
        }),
    ))
}

/// Dialog UI toggle: full file-operations toolbar vs compact dialog toolbar.
pub(super) fn dialog_full_toolbar(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    unless_portable(sub_row_with(
        t!("settings.dialogs_full_toolbar"),
        Some(t!("settings.dialogs_full_toolbar_desc")),
        switch("dialog-full-toolbar", p.s.dialog_full_toolbar, |st| {
            st.dialog_full_toolbar = !st.dialog_full_toolbar;
        }),
    ))
}

/// Dialog UI toggle: independent preview pane inside dialogs.
pub(super) fn dialog_preview_pane(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    unless_portable(sub_row_with(
        t!("settings.dialogs_preview_pane"),
        Some(t!("settings.dialogs_preview_pane_desc")),
        switch("dialog-preview-pane", p.s.dialog_preview_pane, |st| {
            st.dialog_preview_pane = !st.dialog_preview_pane;
        }),
    ))
}

/// Apps that keep Windows' own Open/Save file dialog instead of Arke.
pub(super) fn dialog_excluded_apps(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let add_box = div()
        .flex()
        .items_center()
        .gap(theme::s_8())
        .child(field(&p.panel.dialog_app_input, p.window, cx).w(theme::scaled_px(180.)))
        .child(
            Button::new(
                "dialog-excluded-add",
                t!("settings.dialogs_excluded_add").to_string(),
            )
            .in_row()
            .key_stop()
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.add_dialog_excluded_app(window, cx);
            })),
        )
        .into_any_element();
    let header = sub_row_with(
        t!("settings.dialogs_excluded"),
        Some(t!("settings.dialogs_excluded_desc")),
        add_box,
    );
    let items = (!p.s.dialog_windows_apps.is_empty()).then(|| {
        let remove_label = t!("settings.dialogs_excluded_remove").into_owned();
        let pills = p.s.dialog_windows_apps.iter().enumerate().map(|(ix, app)| {
            let name = app.clone();
            let rm = app.clone();
            div()
                .h(theme::h_ctl_sm())
                .pl(theme::s_8())
                .pr(theme::s_4())
                .flex()
                .items_center()
                .gap(theme::s_4())
                .rounded(theme::r_4())
                .bg(theme::wash())
                .border_1()
                .border_color(theme::line())
                .text_size(theme::fs_12())
                .text_color(theme::text())
                .child(name)
                .child(
                    IconButton::new(
                        ("dialog-excluded-rm", ix),
                        Icon::Close,
                        remove_label.clone(),
                    )
                    .size(IconButtonSize::Small)
                    .quiet()
                    .danger(true)
                    .key_stop()
                    .on_click(move |_: &ClickEvent, _, cx| {
                        let target = rm.clone();
                        set(cx, |st| {
                            st.dialog_windows_apps
                                .retain(|a| !a.eq_ignore_ascii_case(&target));
                        });
                    }),
                )
        });
        div()
            .pl(theme::s_16() + icon_col() + theme::s_16())
            .pr(theme::s_16())
            .pb(theme::s_12())
            .flex()
            .flex_wrap()
            .gap(theme::s_6())
            .children(pills)
    });
    unless_portable(
        div()
            .flex()
            .flex_col()
            .child(header)
            .children(items)
            .into_any_element(),
    )
}

/// Normalizes a user-entered app name or path to a lowercase `.exe` file name.
fn normalize_dialog_app(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return None;
    }
    let base = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed).trim();
    if base.is_empty() {
        return None;
    }
    let mut lower = base.to_ascii_lowercase();
    if !lower.contains('.') {
        lower.push_str(".exe");
    }
    Some(lower)
}

impl SettingsPanel {
    /// Adds the typed executable name to `Settings::dialog_windows_apps`.
    pub(super) fn add_dialog_excluded_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.dialog_app_input.read(cx).committed_text();
        if let Some(exe) = normalize_dialog_app(&raw) {
            self.dialog_app_input
                .update(cx, |input, cx| input.set_text("", cx));
            SettingsStore::global(cx).update(cx, |store, cx| {
                store.update(
                    |st| {
                        if !st
                            .dialog_windows_apps
                            .iter()
                            .any(|a| a.eq_ignore_ascii_case(&exe))
                        {
                            st.dialog_windows_apps.push(exe);
                            st.dialog_windows_apps.sort();
                        }
                    },
                    cx,
                );
            });
        }
        window.focus(&self.focus, cx);
    }

    pub(super) fn on_dialog_app_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Changed => {}
            InputEvent::Confirm => self.add_dialog_excluded_app(window, cx),
            InputEvent::Cancel => window.focus(&self.focus, cx),
        }
    }
}
