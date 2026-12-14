//! Fork satellite module for list/grid rows: color-tag dots and note indicator badges.

use arke_core::Entry;
use gpui::{AnyElement, App, div, prelude::*};

use crate::explorer::Explorer;
use crate::theme;

impl Explorer {
    /// Crisp color-tag dots (up to 3 + overflow count) and subtle note glyph for `entry`, or
    /// `None` in the fast path when no metadata exists (single lookup, zero tag allocations).
    pub(super) fn catalog_badges_for(&self, entry: &Entry, cx: &App) -> Option<AnyElement> {
        let dir = self.current_path()?;
        let store = crate::catalog_store::CatalogStore::try_global(cx)?;
        let cat = store.read(cx);
        if !cat.has_any_metadata() {
            return None;
        }
        let path = dir.join(&*entry.name);
        let summary = cat.badge_summary(&path)?;
        let dots = summary.colors[..usize::from(summary.shown)]
            .iter()
            .map(|color| {
                div()
                    .size(theme::s_8())
                    .rounded(theme::R_FULL)
                    .flex_none()
                    .bg(theme::tag_dot(color.key()))
            });
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::s_4())
                .children(dots)
                .when(summary.extra > 0, |d| {
                    d.child(
                        div()
                            .text_size(theme::fs_11())
                            .text_color(theme::text_subtle())
                            .child(format!("+{}", summary.extra)),
                    )
                })
                .when(summary.has_note, |d| {
                    d.child(
                        gpui::svg()
                            .path(crate::assets::Icon::PageLine.path())
                            .size(theme::icon_sm())
                            .flex_none()
                            .text_color(theme::text_subtle()),
                    )
                })
                .into_any_element(),
        )
    }
}
