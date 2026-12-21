//! Fork satellite module for Explorer context menu: Tags, Edit note, Add to collection, and
//! Find duplicates entries & command dispatch.

use std::path::{Path, PathBuf};

use gpui::{App, Context};
use rust_i18n::t;

use super::access::own_access;
use super::{MenuCommand, MenuEntry, checked_item, item, lab};
use crate::assets::Icon;
use crate::explorer::{Explorer, ExplorerEvent};

/// Adds Tags, Edit note, Add to collection, and Find duplicates entries to the Explorer context
/// menu (skipped in Open/Save picker windows) without perturbing upstream menu ordering.
pub(super) fn add_catalog_items(
    entries: &mut Vec<MenuEntry>,
    targets: &[(PathBuf, bool)],
    current_dir: Option<&Path>,
    picker_active: bool,
    search_mode: bool,
    cx: &App,
) {
    use MenuCommand as C;
    use arke_catalog::store::CollectionKind;

    if picker_active {
        return;
    }

    let mut extra = Vec::new();
    let cat_store = crate::catalog_store::CatalogStore::try_global(cx);
    let paths: Vec<PathBuf> = targets.iter().map(|(p, _)| p.clone()).collect();

    if !paths.is_empty() {
        extra.push(build_tags_submenu(&paths, cat_store.as_ref(), cx));

        if !search_mode {
            extra.push(item(
                lab("batch_rename", t!("batch_rename.menu")),
                Some("Shift+F2"),
                C::BatchRename,
            ));
        }
        if paths.len() == 1 {
            extra.push(item(
                lab("catalog_note", t!("catalog.edit_note")),
                None,
                C::EditNote,
            ));
            if !arke_core::site::off_disk(&paths[0]) {
                extra.push(item(
                    lab("check_locks", t!("locks.menu")),
                    None,
                    C::CheckLocks,
                ));
            }
        }

        let mut col_children: Vec<MenuEntry> = Vec::new();
        if let Some(store) = &cat_store {
            let cat = store.read(cx);
            for col in cat.collections() {
                if matches!(col.kind, CollectionKind::Manual { .. }) {
                    col_children.push(item(col.name.clone(), None, C::AddToCollection(col.id)));
                }
            }
            if !col_children.is_empty() {
                col_children.push(MenuEntry::Separator);
            }
        }
        col_children.push(item(t!("catalog.new_collection"), None, C::NewCollection));
        let col_label = t!("catalog.add_to_collection");
        let col_access = own_access("catalog_collection", &col_label, None);
        extra.push(MenuEntry::Submenu {
            label: col_label.into(),
            access: col_access,
            enabled: true,
            icon: None,
            glyph: Some(Icon::Shelf),
            children: col_children,
            shell: false,
            lazy: None,
            key: None,
            pin: None,
        });
    }

    let dup_folder = match targets {
        [(path, true)] => Some(path.as_path()),
        [] => current_dir,
        _ => None,
    };
    if dup_folder.is_some_and(|p| !arke_core::site::off_disk(p)) {
        extra.push(item(
            lab("catalog_dups", t!("dedup.find_here")),
            None,
            C::FindDuplicates,
        ));
        extra.push(item(
            lab("disk_usage", t!("disk_usage.analyze_here")),
            None,
            C::AnalyzeDiskUsage,
        ));
    }

    if extra.is_empty() {
        return;
    }
    let at = entries
        .iter()
        .position(|e| matches!(e, MenuEntry::Item(it) if it.command == C::Properties))
        .unwrap_or(entries.len());
    entries.splice(at..at, extra);
}

fn build_tags_submenu(
    paths: &[PathBuf],
    cat_store: Option<&gpui::Entity<crate::catalog_store::CatalogStore>>,
    cx: &App,
) -> MenuEntry {
    use MenuCommand as C;
    let mut tag_children: Vec<MenuEntry> = Vec::new();
    if let Some(store) = cat_store {
        let cat = store.read(cx);
        for tag in cat.tags() {
            let all_tagged = paths.iter().all(|p| cat.has_tag(p, tag.id));
            tag_children.push(checked_item(
                tag.name.clone(),
                None,
                C::ToggleTag(tag.id),
                all_tagged,
            ));
        }
        if !tag_children.is_empty() {
            tag_children.push(MenuEntry::Separator);
        }
    }
    tag_children.push(item(t!("catalog.new_tag"), None, C::NewTag));
    let tags_label = t!("catalog.tags");
    let tags_access = own_access("catalog_tags", &tags_label, None);
    MenuEntry::Submenu {
        label: tags_label.into(),
        access: tags_access,
        enabled: true,
        icon: None,
        glyph: Some(Icon::Accent),
        children: tag_children,
        shell: false,
        lazy: None,
        key: None,
        pin: None,
    }
}

impl Explorer {
    /// Executes a catalog-related context menu command (`ToggleTag`, `NewTag`, `EditNote`,
    /// `AddToCollection`, `NewCollection`, `FindDuplicates`).
    pub(super) fn run_catalog_command(
        &mut self,
        cmd: MenuCommand,
        targets: Vec<(PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) {
        use MenuCommand as C;
        match cmd {
            C::ToggleTag(tag_id) => {
                let paths: Vec<PathBuf> = targets.into_iter().map(|(p, _)| p).collect();
                if !paths.is_empty() {
                    crate::catalog_store::CatalogStore::global(cx).update(cx, |cat, cx| {
                        cat.toggle_tag_for_all(&paths, tag_id, cx);
                    });
                }
            }
            C::NewTag => {
                let paths: Vec<PathBuf> = targets.into_iter().map(|(p, _)| p).collect();
                cx.emit(ExplorerEvent::OpenTagDialog { paths });
            }
            C::EditNote => {
                if let Some((path, _)) = targets.into_iter().next() {
                    cx.emit(ExplorerEvent::OpenNoteDialog { path });
                }
            }
            C::AddToCollection(col_id) => {
                let paths: Vec<PathBuf> = targets.into_iter().map(|(p, _)| p).collect();
                if !paths.is_empty() {
                    let store = crate::catalog_store::CatalogStore::global(cx);
                    let name = store
                        .read(cx)
                        .data()
                        .collection(col_id)
                        .map_or_default(|c| c.name.clone());
                    let added =
                        store.update(cx, |cat, cx| cat.add_to_collection(col_id, &paths, cx));
                    if added > 0 {
                        self.notice.text = Some(
                            t!(
                                "catalog.added_to_collection",
                                count = added,
                                name = name.as_str()
                            )
                            .into_owned(),
                        );
                    }
                }
            }
            C::NewCollection => {
                let paths: Vec<PathBuf> = targets.into_iter().map(|(p, _)| p).collect();
                cx.emit(ExplorerEvent::OpenCollectionDialog { paths });
            }
            C::FindDuplicates => {
                let root = match targets.as_slice() {
                    [(path, true)] => Some(path.clone()),
                    [] => self.current_path().map(PathBuf::from),
                    _ => None,
                };
                if let Some(root) = root {
                    cx.emit(ExplorerEvent::OpenDedupPage { root });
                }
            }
            C::AnalyzeDiskUsage => {
                let root = match targets.as_slice() {
                    [(path, true)] => Some(path.clone()),
                    [] => self.current_path().map(PathBuf::from),
                    _ => None,
                };
                if let Some(root) = root {
                    cx.emit(ExplorerEvent::OpenDiskUsagePage { root });
                }
            }
            C::CheckLocks => {
                if let Some((path, _)) = targets.into_iter().next() {
                    cx.emit(ExplorerEvent::CheckLocks { path });
                }
            }
            _ => {}
        }
    }
}
