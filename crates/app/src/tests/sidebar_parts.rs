//! GPUI tests: the sidebar's Tags, Collections and tools row, each hidden and shown on its own
//! from its menu or in Settings, in every window, with what they do still in the menus.

use super::screen::Screen;
use super::side_menus::{labels, pick, right_click as right_click_drawn};
use super::*;
use crate::settings::{Settings, SettingsStore};

const TAGS: &str = "catalog-tags-header";
const COLLECTIONS: &str = "catalog-cols-header";
const DUPLICATES: &str = "sidebar-dedup";
const DISK_USAGE: &str = "sidebar-disk-usage";

fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![dir("sub"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\w\sub", Vec::new());
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1600.)));
    cx.run_until_parked();
    (ws, cx)
}

fn change(cx: &mut VisualTestContext, f: impl FnOnce(&mut Settings) + 'static) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    cx.run_until_parked();
}

/// Whether the settings show the tags, the collections and the tools.
fn stored(cx: &mut VisualTestContext) -> [bool; 3] {
    cx.update(|_, cx| {
        let s = &SettingsStore::global(cx).read(cx).settings;
        [s.sidebar_tags, s.sidebar_collections, s.sidebar_tools]
    })
}

/// Whether the sidebar draws the tags, the collections and the tools, in a window nothing but the
/// settings asked to draw again. The rest of it is there in any case.
fn drawn(cx: &mut VisualTestContext) -> [bool; 3] {
    cx.run_until_parked();
    for id in ["this-pc-header", "network-header", "tabs-header"] {
        assert!(cx.debug_bounds(id).is_some(), "{id} stays");
    }
    let tools = cx.debug_bounds(DUPLICATES).is_some();
    assert_eq!(tools, cx.debug_bounds(DISK_USAGE).is_some(), "one row");
    [
        cx.debug_bounds(TAGS).is_some(),
        cx.debug_bounds(COLLECTIONS).is_some(),
        tools,
    ]
}

/// All three are there until they are switched off, and each setting hides its part and no other,
/// at once and in every open window.
#[gpui::test]
fn each_setting_hides_its_part_in_every_window(cx: &mut TestAppContext) {
    let mut other = cx.clone();
    let (_first, cx) = window(cx);
    let (_second, other) = window(&mut other);
    assert_eq!(drawn(cx), [true; 3], "as before for who changes nothing");
    assert_eq!(drawn(other), [true; 3]);

    let set: [fn(&mut Settings, bool); 3] = [
        |s, on| s.sidebar_tags = on,
        |s, on| s.sidebar_collections = on,
        |s, on| s.sidebar_tools = on,
    ];
    for (ix, set) in set.into_iter().enumerate() {
        let mut want = [true; 3];
        want[ix] = false;
        change(cx, move |s| set(s, false));
        assert_eq!(drawn(cx), want);
        assert_eq!(drawn(other), want, "the other window");
        change(cx, move |s| set(s, true));
        assert_eq!(drawn(cx), [true; 3]);
        assert_eq!(drawn(other), [true; 3]);
    }

    change(cx, |s| {
        s.sidebar_tags = false;
        s.sidebar_collections = false;
        s.sidebar_tools = false;
    });
    assert_eq!(drawn(cx), [false; 3], "and all of them together");
    assert_eq!(drawn(other), [false; 3]);
}

/// Settings › Sidebar and Home has a switch for each, marked New.
#[gpui::test]
fn settings_has_a_switch_for_each(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.page_sidebar_home"));
    assert!(cx.debug_bounds("fork-new").is_some());
    let titles = [
        t!("fork.side_tags"),
        t!("fork.side_collections"),
        t!("fork.side_tools"),
    ];
    for (ix, title) in titles.iter().enumerate() {
        let mut want = [true; 3];
        want[ix] = false;
        press_as(cx, "Switch", title);
        assert_eq!(stored(cx), want, "{title}");
        assert_eq!(drawn(cx), want, "{title}");
        press_as(cx, "Switch", title);
        assert_eq!(stored(cx), [true; 3], "{title}");
        assert_eq!(drawn(cx), [true; 3], "{title}");
    }
}

/// A right click on each offers to hide it, and "Show hidden items" brings it back.
#[gpui::test]
fn each_hides_from_its_menu_and_comes_back(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    let show = t!("layout.show_hidden").into_owned();
    let parts = [
        (TAGS, t!("catalog.tags")),
        (COLLECTIONS, t!("catalog.collections")),
        (DUPLICATES, t!("fork.side_tools_name")),
    ];
    for (ix, (at, name)) in parts.iter().enumerate() {
        let hide = t!("layout.hide_item", name = name).into_owned();
        right_click_drawn(cx, at);
        let rows = labels(cx).expect("a menu");
        assert_eq!(rows.first(), Some(&hide));
        assert!(!rows.contains(&show), "nothing is hidden: {rows:?}");
        pick(cx, &hide);
        let mut want = [true; 3];
        want[ix] = false;
        assert_eq!(stored(cx), want, "{name}");
        assert_eq!(drawn(cx), want, "{name}");

        right_click_drawn(cx, "tab-list-end");
        pick(cx, &show);
        assert_eq!(labels(cx), Some(vec![name.to_string()]));
        pick(cx, name);
        assert_eq!(stored(cx), [true; 3], "{name}");
        assert_eq!(drawn(cx), [true; 3], "{name}");
    }
}

/// A window with all three hidden.
fn window_without(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let (ws, cx) = window(cx);
    change(cx, |s| {
        s.sidebar_tags = false;
        s.sidebar_collections = false;
        s.sidebar_tools = false;
    });
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    (view, cx)
}

/// With the sections hidden, a file's menu still tags it and offers the collections.
#[gpui::test]
fn a_file_is_tagged_without_the_sections(cx: &mut TestAppContext) {
    use crate::catalog_store::CatalogStore;
    let (view, cx) = window_without(cx);
    // The folder comes before the file.
    right_click(&view, cx, Some(1));
    let rows = menu_labels(&view, cx).unwrap();
    for name in [t!("catalog.tags"), t!("catalog.add_to_collection")] {
        assert!(rows.contains(&format!("{name} ›")), "{name} in {rows:?}");
    }
    let tag = cx.update(|_, cx| {
        CatalogStore::global(cx).update(cx, |c, cx| {
            let tag = c.create_tag("Later", arke_catalog::store::TagColor::Blue, cx);
            tag.expect("a new tag").id
        })
    });
    run_command(&view, cx, MenuCommand::ToggleTag(tag));
    let path = Path::new(r"C:\w").join("a.txt");
    assert!(cx.update(|_, cx| CatalogStore::global(cx).read(cx).has_tag(&path, tag)));
}

/// With their row hidden, both tools open from a folder's menu, and Disk usage as a command.
#[gpui::test]
fn the_tools_open_without_their_row(cx: &mut TestAppContext) {
    let shown = |cx: &mut VisualTestContext, title: &str| {
        cx.run_until_parked();
        screen::connect(cx);
        Screen::read(cx).find(title).is_some()
    };
    for (command, title) in [
        (MenuCommand::FindDuplicates, t!("dedup.title")),
        (MenuCommand::AnalyzeDiskUsage, t!("disk_usage.title")),
    ] {
        let (view, cx) = window_without(cx);
        assert!(!shown(cx, &title), "{title} is nowhere yet");
        right_click(&view, cx, Some(0));
        run_command(&view, cx, command);
        assert!(shown(cx, &title), "{title} opened");
    }
    let (_view, cx) = window_without(cx);
    cx.dispatch_action(crate::workspace::OpenDiskUsage);
    assert!(shown(cx, &t!("disk_usage.title")));
}
