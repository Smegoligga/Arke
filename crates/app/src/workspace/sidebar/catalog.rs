//! Sidebar sections for the user catalog: Color Tags, Collections & Smart Folders, Offline Drives,
//! and quick Duplicate Finder launch.
//!
//! Styled identically to native sidebar sections (`sections.rs` / `tree.rs`): `section_label`
//! (14 px semibold, 16 px icon), no hover background on headings, hover-revealed chevron that
//! collapses/expands, `IconButtonSize::Compact` action buttons on the right, and standard
//! `h_row_side` / 16 px-icon rows below. Supports drag-and-drop directly onto tags and manual
//! collections.

use std::borrow::Cow;

use arke_catalog::store::{CollectionId, CollectionKind, TagId};
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, InteractiveElement as _, MouseButton,
    MouseDownEvent, SharedString, Stateful, Window, div, prelude::*, svg,
};
use rust_i18n::t;

use super::sections::{section_label, section_rule};
use super::{Sidebar, SidebarAction, SidebarEvent, row};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::catalog_store::CatalogStore;
use crate::components::{IconButton, IconButtonSize};
use crate::explorer::drop_policy::Target as DropTarget;
use crate::explorer::{Added, DropPlace, TakesDrops as _};
use crate::settings::{Settings, SettingsStore};
use crate::theme;
use crate::workspace::arrange::LayoutAction;
use crate::workspace::{TooltipBelowExt as _, Workspace};

/// A part drawn here that can be hidden, from its own menu or in Settings › Sidebar and Home.
/// Only the sidebar changes: the menus, the search and the pages work the same without it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum SidebarPart {
    Tags,
    Collections,
    /// The row with Duplicate files and Disk usage.
    Tools,
}

impl SidebarPart {
    /// In the order drawn.
    pub(in crate::workspace) const ALL: [Self; 3] = [Self::Tags, Self::Collections, Self::Tools];

    pub(in crate::workspace) const fn shown(self, s: &Settings) -> bool {
        match self {
            Self::Tags => s.sidebar_tags,
            Self::Collections => s.sidebar_collections,
            Self::Tools => s.sidebar_tools,
        }
    }

    pub(in crate::workspace) const fn set_shown(self, s: &mut Settings, shown: bool) {
        match self {
            Self::Tags => s.sidebar_tags = shown,
            Self::Collections => s.sidebar_collections = shown,
            Self::Tools => s.sidebar_tools = shown,
        }
    }

    /// What the menus call it.
    pub(in crate::workspace) fn name(self) -> Cow<'static, str> {
        match self {
            Self::Tags => t!("catalog.tags"),
            Self::Collections => t!("catalog.collections"),
            Self::Tools => t!("fork.side_tools_name"),
        }
    }
}

/// Collapse state for the sidebar's catalog sections.
#[derive(Default)]
pub(super) struct CatalogSidebarState {
    pub(super) tags_collapsed: bool,
    pub(super) cols_collapsed: bool,
    pub(super) offline_collapsed: bool,
}

impl Sidebar {
    /// Renders the collapsible Tags, Collections, Offline Drives, and Duplicate Finder sections
    /// below the standard sidebar sections (omitted in Open/Save picker windows), without the
    /// parts the user hid ([`SidebarPart`]).
    pub(super) fn render_catalog_sections(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(store) = CatalogStore::try_global(cx) else {
            return Vec::new();
        };
        let [tags, collections, tools] = {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            SidebarPart::ALL.map(|part| part.shown(settings))
        };
        let mut out: Vec<AnyElement> = Vec::new();
        if tags {
            self.push_tags_section(&mut out, &store, cx);
        }
        if collections {
            self.push_collections_section(&mut out, &store, cx);
        }
        if !store.read(cx).offline_volumes().is_empty() {
            self.push_offline_section(&mut out, &store, cx);
        }
        if tools {
            Self::push_tools_row(&mut out, cx);
        }
        out
    }

    /// A right click on `part`: Hide, then the menu of the sidebar's empty space, as the other
    /// sections' headings have.
    fn part_menu(
        part: SidebarPart,
        cx: &Context<Self>,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |_, e: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            let mut items = vec![row(
                t!("layout.hide_item", name = part.name()),
                SidebarAction::Layout(LayoutAction::ShowPart(part, false)),
            )];
            items.extend(Workspace::sidebar_space_menu(cx));
            cx.emit(SidebarEvent::OpenMenu {
                position: e.position,
                items,
            });
        })
    }

    fn push_tags_section(
        &self,
        out: &mut Vec<AnyElement>,
        store: &gpui::Entity<CatalogStore>,
        cx: &mut Context<Self>,
    ) {
        out.push(section_rule("catalog-tags"));
        let new_tag_btn = IconButton::new(
            "sidebar-new-tag",
            Icon::Plus,
            t!("catalog.new_tag").into_owned(),
        )
        .size(IconButtonSize::Compact)
        .icon_color(theme::text_subtle())
        .into_div()
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            let _ = this.workspace.update(cx, |ws, cx| {
                ws.open_new_tag_modal(Vec::new(), window, cx);
            });
        }))
        .tooltip_below(t!("catalog.new_tag"))
        .into_any_element();

        out.push(
            self.catalog_section_header(
                "catalog-tags-header",
                Icon::Accent,
                t!("catalog.tags").into_owned(),
                self.catalog_ui.tags_collapsed,
                vec![new_tag_btn],
                |this, cx| {
                    this.catalog_ui.tags_collapsed = !this.catalog_ui.tags_collapsed;
                    cx.notify();
                },
                cx,
            )
            .on_mouse_down(MouseButton::Right, Self::part_menu(SidebarPart::Tags, cx))
            .into_any_element(),
        );
        if self.catalog_ui.tags_collapsed {
            return;
        }
        let cat = store.read(cx);
        let tags = cat.tags();
        if tags.is_empty() {
            out.push(
                div()
                    .flex_none()
                    .h(theme::h_row_side())
                    .flex()
                    .items_center()
                    .pl(theme::s_32())
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(t!("catalog.no_tags").into_owned())
                    .into_any_element(),
            );
            return;
        }
        let rows: Vec<_> = tags
            .iter()
            .map(|tag| (tag.id, tag.name.clone(), tag.color, cat.tag_count(tag.id)))
            .collect();
        for (tag_id, tag_name, color, count) in rows {
            let lead = div()
                .size(theme::icon())
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .size(theme::scaled_px(10.))
                        .rounded(theme::R_FULL)
                        .bg(theme::tag_dot(color.key())),
                )
                .into_any_element();
            out.push(catalog_item_row(
                ("sidebar-tag", tag_id.0),
                SharedString::from(format!("sidebar-tag-grp-{}", tag_id.0)),
                lead,
                tag_name,
                (count > 0).then_some(count),
                Some(tag_drop_place(tag_id, &self.workspace)),
                ("del-tag", tag_id.0),
                t!("catalog.delete_tag").into_owned(),
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    let _ = this.workspace.update(cx, |ws, cx| {
                        ws.open_catalog_tag(tag_id, false, window, cx);
                    });
                }),
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    CatalogStore::global(cx).update(cx, |c, cx| {
                        c.delete_tag(tag_id, cx);
                    });
                }),
            ));
        }
    }

    fn push_collections_section(
        &self,
        out: &mut Vec<AnyElement>,
        store: &gpui::Entity<CatalogStore>,
        cx: &mut Context<Self>,
    ) {
        out.push(section_rule("catalog-cols"));
        let smart_btn = IconButton::new(
            "sidebar-new-smart",
            Icon::Search,
            t!("catalog.new_smart_folder").into_owned(),
        )
        .size(IconButtonSize::Compact)
        .icon_color(theme::text_subtle())
        .into_div()
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            let _ = this.workspace.update(cx, |ws, cx| {
                ws.open_new_smart_folder_modal(window, cx);
            });
        }))
        .tooltip_below(t!("catalog.new_smart_folder"))
        .into_any_element();

        let new_col_btn = IconButton::new(
            "sidebar-new-col",
            Icon::Plus,
            t!("catalog.new_collection").into_owned(),
        )
        .size(IconButtonSize::Compact)
        .icon_color(theme::text_subtle())
        .into_div()
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            let _ = this.workspace.update(cx, |ws, cx| {
                ws.open_new_collection_modal(Vec::new(), window, cx);
            });
        }))
        .tooltip_below(t!("catalog.new_collection"))
        .into_any_element();

        out.push(
            self.catalog_section_header(
                "catalog-cols-header",
                Icon::Shelf,
                t!("catalog.collections").into_owned(),
                self.catalog_ui.cols_collapsed,
                vec![smart_btn, new_col_btn],
                |this, cx| {
                    this.catalog_ui.cols_collapsed = !this.catalog_ui.cols_collapsed;
                    cx.notify();
                },
                cx,
            )
            .on_mouse_down(
                MouseButton::Right,
                Self::part_menu(SidebarPart::Collections, cx),
            )
            .into_any_element(),
        );
        if self.catalog_ui.cols_collapsed {
            return;
        }
        let rows: Vec<_> = store
            .read(cx)
            .collections()
            .iter()
            .map(|col| {
                let (art, count, can_drop) = match &col.kind {
                    CollectionKind::Manual { items } => (
                        crate::place_art::PlaceArt::CollectionManual,
                        Some(items.len()),
                        true,
                    ),
                    CollectionKind::Smart { .. } => {
                        (crate::place_art::PlaceArt::CollectionSmart, None, false)
                    }
                };
                (col.id, col.name.clone(), col.color, art, count, can_drop)
            })
            .collect();
        for (col_id, col_name, color, art, count, can_drop) in rows {
            let lead = crate::place_icons::icon_toned(
                art,
                crate::place_art::PlaceTone::from_tag_key(color.key()),
                theme::icon(),
            );
            out.push(catalog_item_row(
                ("sidebar-col", col_id.0),
                SharedString::from(format!("sidebar-col-grp-{}", col_id.0)),
                lead,
                col_name,
                count.filter(|c| *c > 0),
                can_drop.then(|| collection_drop_place(col_id, &self.workspace)),
                ("del-col", col_id.0),
                t!("catalog.delete_collection").into_owned(),
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    let _ = this.workspace.update(cx, |ws, cx| {
                        ws.open_catalog_collection(col_id, false, window, cx);
                    });
                }),
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    CatalogStore::global(cx).update(cx, |c, cx| {
                        c.delete_collection(col_id, cx);
                    });
                }),
            ));
        }
    }

    fn push_offline_section(
        &self,
        out: &mut Vec<AnyElement>,
        store: &gpui::Entity<CatalogStore>,
        cx: &mut Context<Self>,
    ) {
        out.push(section_rule("catalog-offline"));
        out.push(
            self.catalog_section_header(
                "catalog-offline-header",
                Icon::Drive,
                t!("offline.drives").into_owned(),
                self.catalog_ui.offline_collapsed,
                Vec::new(),
                |this, cx| {
                    this.catalog_ui.offline_collapsed = !this.catalog_ui.offline_collapsed;
                    cx.notify();
                },
                cx,
            )
            .into_any_element(),
        );
        if self.catalog_ui.offline_collapsed {
            return;
        }
        let rows: Vec<_> = store
            .read(cx)
            .offline_volumes()
            .iter()
            .map(|vol| (vol.id.clone(), vol.display_name()))
            .collect();
        for (ix, (vol_id, label)) in rows.into_iter().enumerate() {
            let del_id = vol_id.clone();
            let lead =
                crate::place_icons::icon(crate::place_art::PlaceArt::OfflineDrive, theme::icon());
            out.push(catalog_item_row(
                ("sidebar-offline", ix),
                SharedString::from(format!("sidebar-offline-grp-{ix}")),
                lead,
                label,
                None,
                None,
                ("del-off", ix),
                t!("offline.delete_snapshot").into_owned(),
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    let _ = this.workspace.update(cx, |ws, cx| {
                        ws.open_offline_drive(vol_id.clone(), false, window, cx);
                    });
                }),
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    CatalogStore::global(cx).update(cx, |c, cx| {
                        c.remove_offline_volume(del_id.clone(), cx);
                    });
                }),
            ));
        }
    }

    /// Compact single-row bar housing both Duplicate Finder and Disk Usage Treemap side-by-side
    /// so sidebar tools never shrink vertical tab room in short windows.
    fn push_tools_row(out: &mut Vec<AnyElement>, cx: &mut Context<Self>) {
        out.push(section_rule("catalog-dedup"));
        let dedup_label = t!("dedup.title").into_owned();
        let disk_label = t!("disk_usage.title").into_owned();
        out.push(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(theme::s_4())
                .h(theme::h_row_side())
                .on_mouse_down(MouseButton::Right, Self::part_menu(SidebarPart::Tools, cx))
                .child(
                    div()
                        .id("sidebar-dedup")
                        .debug_selector(|| "sidebar-dedup".to_owned())
                        .a11y_button(dedup_label.clone())
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .gap(theme::s_6())
                        .px(theme::s_6())
                        .rounded(theme::r_8())
                        .hover(|s| s.bg(theme::wash()))
                        .cursor_pointer()
                        .tooltip_below(dedup_label.clone())
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            let _ = this.workspace.update(cx, |ws, cx| {
                                let root = ws.current_dir(cx);
                                ws.open_dedup_page(root, false, window, cx);
                            });
                        }))
                        .child(crate::place_icons::icon(
                            crate::place_art::PlaceArt::Duplicates,
                            theme::icon(),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(theme::fs_12())
                                .text_color(theme::text())
                                .truncate()
                                .child(dedup_label),
                        ),
                )
                .child(
                    div()
                        .id("sidebar-disk-usage")
                        .debug_selector(|| "sidebar-disk-usage".to_owned())
                        .a11y_button(disk_label.clone())
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .gap(theme::s_6())
                        .px(theme::s_6())
                        .rounded(theme::r_8())
                        .hover(|s| s.bg(theme::wash()))
                        .cursor_pointer()
                        .tooltip_below(disk_label.clone())
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            let _ = this.workspace.update(cx, |ws, cx| {
                                let root = ws.current_dir(cx);
                                ws.open_disk_usage_page(root, false, window, cx);
                            });
                        }))
                        .child(crate::place_icons::icon(
                            crate::place_art::PlaceArt::Drive,
                            theme::icon(),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(theme::fs_12())
                                .text_color(theme::text())
                                .truncate()
                                .child(disk_label),
                        ),
                )
                .into_any_element(),
        );
    }

    /// Native-style collapsible sidebar section heading matching `sections.rs::section_header`:
    /// 14 px semibold text + 16 px muted icon, no hover background wash, hover-revealed chevron
    /// (always visible while collapsed), right-aligned action buttons, and a11y open/close support.
    fn catalog_section_header(
        &self,
        id: &'static str,
        icon: Icon,
        title: String,
        collapsed: bool,
        buttons: Vec<AnyElement>,
        toggle: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let _ = self;
        let glyph = svg()
            .path(Icon::ChevronRight.path())
            .size(theme::icon_sm())
            .text_color(theme::text_subtle())
            .with_transformation(gpui::Transformation::rotate(gpui::percentage(
                if collapsed { 0. } else { 0.25 },
            )));
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .a11y_button(title.clone())
            .a11y_open_close(!collapsed, cx.entity().downgrade(), move |this, _, cx| {
                toggle(this, cx);
            })
            .group(id)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .rounded(theme::r_8())
            .cursor_pointer()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .child(section_label(id, icon, title))
                    .child(
                        div()
                            .h(theme::h_row_side())
                            .ml(-theme::s_4())
                            .flex()
                            .flex_none()
                            .items_center()
                            .when(!collapsed, |d| {
                                d.invisible().group_hover(id, gpui::Styled::visible)
                            })
                            .child(glyph),
                    ),
            )
            .when(!buttons.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_none()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .children(buttons),
                )
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                toggle(this, cx);
            }))
    }
}

/// Shared row layout for sidebar Tags, Collections, and Offline Drives (icon + truncated label +
/// optional count + hover-revealed delete button + optional drag-and-drop target).
#[expect(clippy::too_many_arguments, reason = "shared sidebar row builder")]
fn catalog_item_row(
    id: impl Into<ElementId>,
    grp: SharedString,
    lead: AnyElement,
    label: String,
    count: Option<usize>,
    drop: Option<DropPlace>,
    del_id: impl Into<ElementId>,
    del_tip: String,
    on_open: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    on_delete: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .group(grp.clone())
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .gap(theme::s_6())
        .h(theme::h_row_side())
        .px(theme::s_8())
        .rounded(theme::r_8())
        .hover(|s| s.bg(theme::wash()))
        .cursor_pointer()
        .on_click(on_open)
        .when_some(drop, gpui::Stateful::drop_target)
        .child(
            div()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .min_w_0()
                .child(lead)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(theme::text())
                        .truncate()
                        .child(label),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::s_4())
                .when_some(count, |d, c| {
                    d.child(
                        div()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_subtle())
                            .child(c.to_string()),
                    )
                })
                .child(
                    div()
                        .invisible()
                        .group_hover(grp, gpui::Styled::visible)
                        .child(
                            IconButton::new(del_id, Icon::Close, del_tip)
                                .size(IconButtonSize::Small)
                                .icon_color(theme::text_subtle())
                                .on_click(on_delete),
                        ),
                ),
        )
        .into_any_element()
}

fn tag_drop_place(tag_id: TagId, ws: &gpui::WeakEntity<Workspace>) -> DropPlace {
    DropPlace::new(DropTarget::Shelf, Workspace::tab_target(ws))
        .key(format!("catalog-tag-{}", tag_id.0))
        .on_add(move |added, _, cx| {
            if let Added::Shelf(items) = added {
                let paths: Vec<_> = items.into_iter().map(|(p, _)| p).collect();
                if !paths.is_empty() {
                    CatalogStore::global(cx).update(cx, |c, cx| {
                        c.add_tag_to_all(&paths, tag_id, cx);
                    });
                }
            }
        })
}

fn collection_drop_place(col_id: CollectionId, ws: &gpui::WeakEntity<Workspace>) -> DropPlace {
    DropPlace::new(DropTarget::Shelf, Workspace::tab_target(ws))
        .key(format!("catalog-col-{}", col_id.0))
        .on_add(move |added, _, cx| {
            if let Added::Shelf(items) = added {
                let paths: Vec<_> = items.into_iter().map(|(p, _)| p).collect();
                if !paths.is_empty() {
                    CatalogStore::global(cx).update(cx, |c, cx| {
                        c.add_to_collection(col_id, &paths, cx);
                    });
                }
            }
        })
}
