//! Fork satellite module for `Explorer`: Open / Save picker mode & file-type filter plus live
//! `CatalogStore` change reactivity.

use arke_core::index_query::Query;
use arke_core::wildcard::Wildcard;
use arke_core::{Entry, SearchResults};
use gpui::{Context, Entity};

use super::Explorer;

/// Whether an [`Explorer`] pane is running inside Arke's Open / Save picker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PickerMode {
    #[default]
    Off,
    Active,
}

impl PickerMode {
    pub(crate) const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

/// File-type filter applied to an [`Explorer`] pane shown inside Arke's Open / Save picker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PickerFilter {
    /// Hide files and show folders only (`Mode::Folder`).
    pub(crate) folders_only: bool,
    /// Semicolon-separated wildcard spec (e.g. `"*.png;*.jpg"`); empty or `"*.*"` shows all files.
    pub(crate) spec: String,
}

impl PickerFilter {
    /// Whether this filter restricts which entries are displayed.
    pub(crate) fn is_active(&self) -> bool {
        if self.folders_only {
            return true;
        }
        let spec = self.spec.trim();
        !spec.is_empty() && spec != "*" && spec != "*.*"
    }

    /// Whether `entry` passes this filter (directories always stay visible so users can browse).
    pub(crate) fn allows(&self, entry: &Entry) -> bool {
        if entry.is_dir_like() {
            return true;
        }
        if self.folders_only {
            return false;
        }
        arke_dialog::proto::matches(&self.spec, &entry.name)
    }

    /// The filter as name patterns for a search of the subfolders ([`Query::offered`]), so it
    /// adds only what the folder's own list would show. Folders only: a pattern no file matches.
    pub(super) fn patterns(&self) -> Vec<Wildcard> {
        if self.folders_only {
            return vec![Wildcard::default()];
        }
        if !self.is_active() {
            return Vec::new();
        }
        self.spec
            .split(';')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(Wildcard::new)
            .collect()
    }

    /// `results` of the whole PC without the files this filter hides: the index is asked by the
    /// text typed alone.
    pub(super) fn keep(&self, mut results: SearchResults) -> SearchResults {
        if !self.is_active() {
            return results;
        }
        let exact = results.hits.len().saturating_sub(results.similar);
        let mut similar = 0;
        let mut kept = Vec::with_capacity(results.hits.len());
        for (ix, hit) in results.hits.iter().enumerate() {
            if self.allows(&hit.entry) {
                similar += usize::from(ix >= exact);
                kept.push(std::sync::Arc::clone(hit));
            }
        }
        results.matched = u32::try_from(kept.len()).unwrap_or(u32::MAX);
        results.similar = similar;
        results.hits = std::sync::Arc::new(kept);
        results
    }
}

impl Explorer {
    /// Whether letters typed in the list select by name. Text in the search box takes them
    /// instead; the picker's file-type filter doesn't, though it also makes `is_filtering` true.
    pub(super) fn letters_select(&self) -> bool {
        !self.search.mode && self.query.trim().is_empty()
    }

    /// Configures this pane for Arke's Open / Save picker window.
    pub(crate) fn set_picker_mode(
        &mut self,
        filter: PickerFilter,
        force_hidden: bool,
        cx: &mut Context<Self>,
    ) {
        self.picker_mode = PickerMode::Active;
        let settings = crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .clone();
        self.display.preview_pane = settings.dialog_preview_pane;
        self.display.search_in_path = true;
        self.display.bar = crate::layout::Bar::for_dialog(&settings);
        if force_hidden && !self.display.show_hidden {
            self.display.show_hidden = true;
            self.reload(cx);
        }
        self.set_picker_filter(filter, cx);
        cx.notify();
    }

    /// Updates the picker file-type filter and recomputes the visible list.
    pub(crate) fn set_picker_filter(&mut self, filter: PickerFilter, cx: &mut Context<Self>) {
        if self.picker_filter == filter {
            return;
        }
        self.picker_filter = filter;
        if self.search.mode {
            self.update_search(cx);
        }
        self.ensure_filtered(cx);
        self.resolve_cursor();
        cx.notify();
    }

    /// Reacts to tag/note/collection changes in `CatalogStore`: recomputes live folder filters
    /// (and whole-PC catalog search when active) before repainting tag badges.
    pub(super) fn on_catalog_changed(
        &mut self,
        _: Entity<crate::catalog_store::CatalogStore>,
        cx: &mut Context<Self>,
    ) {
        if self.is_filtering() {
            self.ensure_filtered(cx);
            self.resolve_cursor();
        } else if self.search.mode && self.search.global {
            let parsed = Query::parse(&self.query, crate::platform::sys::clock());
            if parsed.has_catalog_filters() {
                self.run_global(cx);
            }
        }
        cx.notify();
    }
}
