//! GPUI tests: typing in the File name box of an Open or Save window (`file_picker/names.rs`):
//! what the list shows, the names offered under the box and their keys.

use std::fs::File;

use arke_dialog::proto::{ClientMsg, Filter, Mode, Request, Response, read_msg};
use gpui::{EntityInputHandler as _, Focusable as _, Modifiers, px};

use super::*;
use crate::settings::SettingsStore;

/// A picker window over a folder that is on the disk too, as opening and saving look there.
struct Picker<'a> {
    ws: Entity<Workspace>,
    cx: &'a mut VisualTestContext,
    fs: Arc<FakeFs>,
    root: PathBuf,
    /// Stands for the calling app's pipe.
    pipe: tempfile::NamedTempFile,
    _dir: tempfile::TempDir,
}

/// What is in the folder: `jaw` and `arch` files, and a folder of each.
const FOLDERS: &[&str] = &["jaw sets", "old"];
const FILES: &[&str] = &[
    "arch.stl",
    "jaw lower.stl",
    "jaw.obj",
    "my jaw.stl",
    "notes.txt",
];

fn picker(cx: &mut TestAppContext, req: Request) -> Picker<'_> {
    picker_of(cx, req, FOLDERS, FILES)
}

fn picker_of<'a>(
    cx: &'a mut TestAppContext,
    req: Request,
    folders: &[&str],
    files: &[&str],
) -> Picker<'a> {
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
    let fs = FakeFs::new();
    fs.insert_dir(&root, files.iter().map(|name| file(name, 1)).collect());
    for name in files {
        std::fs::write(root.join(name), "x").unwrap();
    }
    // Each adds itself to the folder above it.
    for name in folders {
        std::fs::create_dir(root.join(name)).unwrap();
        fs.insert_dir(root.join(name), vec![file("inside jaw.stl", 1)]);
    }

    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    crate::text_input::set_edit_labels(crate::cli::edit_label);
    cx.executor().allow_parking();
    let pipe = tempfile::NamedTempFile::new().unwrap();
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let services = Services {
        fs: Arc::clone(&fs) as Arc<dyn arke_core::fs::Fs>,
        shell,
        remotes: crate::remote_shell::test_remotes(),
    };
    cx.update(|cx| {
        crate::commands::init(&SettingsStore::global(cx), cx);
        let start = root.clone();
        crate::file_picker::open_for_test(pipe.reopen().unwrap(), req, start, &services, cx);
    });
    let window = cx
        .windows()
        .into_iter()
        .find_map(|w| w.downcast::<Workspace>())
        .unwrap();
    let ws = window.root(cx).unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    cx.simulate_resize(gpui::size(px(1000.), px(700.)));
    cx.update(|window, _| window.activate_window());
    let picker = Picker {
        ws,
        cx,
        fs,
        root,
        pipe,
        _dir: temp,
    };
    let view = picker.pane_entity();
    let root = picker.root.to_string_lossy().into_owned();
    wait_until(picker.cx, &view, "the folder", loaded(&root));
    picker
}

/// "File name extensions" in Settings.
fn show_types(cx: &mut TestAppContext, on: bool) {
    cx.update(|cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|st| st.show_extensions = on, cx);
        });
    });
}

fn stl(mode: Mode) -> Request {
    let filter = |name: &str, spec: &str| Filter {
        name: name.to_owned(),
        spec: spec.to_owned(),
    };
    Request {
        mode,
        filters: vec![
            filter("Models", "*.stl;*.obj"),
            filter("STL", "*.stl"),
            filter("OBJ", "*.obj"),
        ],
        filter_index: 1,
        file_must_exist: true,
        overwrite_prompt: true,
        ..Request::default()
    }
}

/// An Open window for every type of file.
fn any(mode: Mode) -> Request {
    Request {
        filters: Vec::new(),
        ..stl(mode)
    }
}

impl Picker<'_> {
    fn pane_entity(&self) -> Entity<Explorer> {
        self.cx.read(|cx| self.ws.read(cx).active_view().clone())
    }

    fn pane<R>(&mut self, read: impl FnOnce(&Explorer) -> R) -> R {
        let view = self.pane_entity();
        view.update(self.cx, |v, _| read(v))
    }

    /// The names in the list.
    fn list(&mut self) -> Vec<String> {
        self.pane(view_names)
    }

    fn session(&self) -> std::rc::Rc<crate::file_picker::PickSession> {
        self.cx
            .read(|cx| std::rc::Rc::clone(self.ws.read(cx).picker().unwrap()))
    }

    /// The names offered, as a screen reader finds them; none when the list is closed.
    fn offers(&mut self) -> Vec<String> {
        let screen = self.screen();
        rows(&screen)
            .iter()
            .map(|row| row.label().to_owned())
            .collect()
    }

    /// The offer the arrow keys are on.
    fn row(&mut self) -> Option<usize> {
        let screen = self.screen();
        let on = screen.focused()?.id();
        rows(&screen).iter().position(|row| row.id() == on)
    }

    fn screen(&mut self) -> screen::Screen {
        screen::connect(self.cx);
        self.cx.run_until_parked();
        screen::Screen::read(self.cx)
    }

    /// What the File name box holds.
    fn name(&self) -> String {
        let input = self.session().name_input.clone();
        self.cx.read(|cx| input.read(cx).text().to_owned())
    }

    fn focus_box(&mut self) {
        let input = self.session().name_input.clone();
        self.cx.update(|window, cx| {
            let focus = input.focus_handle(cx);
            window.focus(&focus, cx);
        });
        self.cx.run_until_parked();
    }

    /// The keyboard goes to the list.
    fn focus_list(&mut self) {
        self.ws.clone().update_in(self.cx, Workspace::focus_active);
        self.cx.run_until_parked();
    }

    fn type_name(&mut self, text: &str) {
        self.focus_box();
        self.cx.simulate_keystrokes("ctrl-a");
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    /// Clicks what is drawn under the debug selector `what`.
    fn press(&mut self, what: &'static str) {
        let drawn = self.cx.debug_bounds(what).unwrap();
        self.cx.simulate_click(drawn.center(), Modifiers::default());
        self.cx.run_until_parked();
    }

    fn click_row(&mut self, name: &str) {
        let view = self.pane_entity();
        let ix = self
            .list()
            .iter()
            .position(|n| n == name)
            .unwrap_or_else(|| panic!("{name} isn't listed"));
        view.update(self.cx, |v, cx| v.select_index(ix, cx));
        self.cx.run_until_parked();
    }

    fn closed(&mut self) -> bool {
        self.cx.run_until_parked();
        self.cx
            .windows()
            .into_iter()
            .all(|w| w.downcast::<Workspace>().is_none())
    }

    /// Waits for `done`: opening and saving look at the disk on a thread.
    fn wait(&mut self, what: &str, done: impl Fn(&mut Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out waiting for: {what}");
            std::thread::sleep(Duration::from_millis(5));
            self.cx.run_until_parked();
        }
    }

    /// The answer the calling app gets once the window closed.
    fn answer(mut self) -> Response {
        self.wait("the window to close", Self::closed);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let mut pipe: File = self.pipe.reopen().unwrap();
            if let Ok(ClientMsg::Finish(answer)) = read_msg(&mut pipe) {
                return answer;
            }
            assert!(Instant::now() < deadline, "no answer");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The rows of the list of names offered.
fn rows(screen: &screen::Screen) -> Vec<screen::Node<'_>> {
    screen
        .with_role("Menu")
        .filter(|menu| menu.made_as("picker-names"))
        .flat_map(|menu| menu.children())
        .collect()
}

/// The path answered, as the file's name.
fn picked(answer: &Response) -> &str {
    assert!(answer.ok);
    assert_eq!(answer.paths.len(), 1);
    Path::new(&answer.paths[0])
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
}

/// The sidebar of an Open window has the places alone, whether or not Tags, Collections and the
/// tools are hidden in Arke's own windows.
#[gpui::test]
fn the_sidebar_has_no_tags_collections_or_tools(cx: &mut TestAppContext) {
    let p = picker(cx, any(Mode::Open));
    for shown in [true, false] {
        p.cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |store, cx| {
                store.update(
                    |st| {
                        st.sidebar_tags = shown;
                        st.sidebar_collections = shown;
                        st.sidebar_tools = shown;
                    },
                    cx,
                );
            });
        });
        p.cx.run_until_parked();
        assert!(p.cx.debug_bounds("this-pc-header").is_some());
        for part in [
            "catalog-tags-header",
            "catalog-cols-header",
            "sidebar-dedup",
        ] {
            assert!(p.cx.debug_bounds(part).is_none(), "{part}, {shown}");
        }
    }
}

/// Every key narrows the list to the names of this folder that go with what is typed, folders
/// too, within the type of file chosen. The box emptied, the whole list is back.
#[gpui::test]
fn typing_a_name_narrows_the_list(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    let whole = p.list();
    assert_eq!(whole.len(), 6, "no notes.txt: {whole:?}");
    p.type_name("JAW");
    assert_eq!(
        p.list(),
        ["jaw sets", "jaw lower.stl", "jaw.obj", "my jaw.stl"]
    );
    p.keys("space");
    p.cx.simulate_input("low");
    assert_eq!(p.list(), ["jaw lower.stl"]);
    assert!(!p.pane(|v| v.search.mode), "never the subfolders");
    assert!(p.pane(|v| v.query.is_empty()), "nothing in the search box");
    assert_eq!(p.name(), "JAW low");
    p.keys("ctrl-a backspace");
    assert_eq!(p.list(), whole);
    assert!(p.offers().is_empty());
}

/// The search box and the File name box narrow the list together, each on its own.
#[gpui::test]
fn the_search_box_narrows_it_too(cx: &mut TestAppContext) {
    let mut p = picker(cx, any(Mode::Open));
    let view = p.pane_entity();
    search::filter_this_folder(p.cx);
    view.update(p.cx, |v, cx| {
        v.filter_input_for_test().update(cx, |input, cx| {
            input.set_text("stl", cx);
            cx.emit(crate::text_input::InputEvent::Changed);
        });
    });
    p.cx.run_until_parked();
    assert_eq!(p.list(), ["arch.stl", "jaw lower.stl", "my jaw.stl"]);
    p.type_name("jaw");
    assert_eq!(p.list(), ["jaw lower.stl", "my jaw.stl"]);
    p.keys("ctrl-a backspace");
    assert_eq!(p.list(), ["arch.stl", "jaw lower.stl", "my jaw.stl"]);
}

/// The marks of the search box (`!` leaves out, `$` ends, `^` starts) are letters in a name.
#[gpui::test]
fn marks_are_letters_in_a_name(cx: &mut TestAppContext) {
    let files = ["!new.stl", "'q'.stl", "^up.stl", "a$ b.stl", "new.stl"];
    let mut p = picker_of(cx, any(Mode::Open), &[], &files);
    for (typed, found) in [
        ("!new", "!new.stl"),
        ("'q", "'q'.stl"),
        ("^up", "^up.stl"),
        ("a$", "a$ b.stl"),
    ] {
        p.type_name(typed);
        assert_eq!(p.list(), [found], "{typed}");
    }
}

/// Names that start with the text come first, then those with it further on; at most eight. The
/// name typed whole isn't offered.
#[gpui::test]
fn names_starting_with_the_text_are_offered_first(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    p.type_name("jaw");
    assert_eq!(
        p.offers(),
        ["jaw sets", "jaw lower.stl", "jaw.obj", "my jaw.stl"]
    );
    assert_eq!(p.row(), None);
    p.type_name("lower");
    assert_eq!(p.offers(), ["jaw lower.stl"]);
    p.type_name("notes");
    assert!(p.offers().is_empty(), "not of the type chosen");
    p.type_name("jaw.obj");
    assert!(p.offers().is_empty(), "already there");
}

#[gpui::test]
fn at_most_eight_names_are_offered_above_the_box(cx: &mut TestAppContext) {
    let files: Vec<String> = (10..40).map(|n| format!("jaw {n}.stl")).collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let mut p = picker_of(cx, stl(Mode::Open), &[], &files);
    p.type_name("jaw");
    assert_eq!(p.offers().len(), 8);
    let list = p.cx.debug_bounds("picker-names").unwrap();
    let bar = p.cx.debug_bounds("picker-bar").unwrap();
    let input = p.session().name_input.clone();
    let text = p.cx.read(|cx| input.read(cx).bounds_for_test()).unwrap();
    assert!(list.top() >= px(0.) && list.bottom() <= text.top());
    assert!(list.left() <= text.left() && list.right() >= text.right());
    assert!(list.bottom() > bar.top(), "right over the box");
}

/// Down and Up move over the rows and round; Enter puts the row's name in the box, and only the
/// next Enter opens it.
#[gpui::test]
fn enter_takes_the_row_and_then_opens_it(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    p.type_name("jaw");
    p.keys("down down");
    assert_eq!(p.row(), Some(1));
    p.keys("up up");
    assert_eq!(p.row(), Some(3));
    p.keys("down down down");
    assert_eq!(p.row(), Some(2));
    assert_eq!(p.name(), "jaw", "the box waits for Enter");
    p.keys("enter");
    assert_eq!(p.name(), "jaw.obj");
    assert!(p.offers().is_empty());
    assert!(!p.closed());
    p.keys("enter");
    assert_eq!(picked(&p.answer()), "jaw.obj");
}

/// Enter held down a moment too long is still the press that took the row.
#[gpui::test]
fn a_held_enter_only_takes_the_row(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    p.type_name("my");
    p.keys("down enter");
    for _ in 0..3 {
        p.cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
            is_held: true,
            prefer_character_input: false,
        });
        p.cx.run_until_parked();
    }
    std::thread::sleep(Duration::from_millis(100));
    assert!(!p.closed());
    assert_eq!(p.name(), "my jaw.stl");
    p.keys("enter");
    assert_eq!(picked(&p.answer()), "my jaw.stl");
}

/// Both at once, before the first has been drawn.
#[gpui::test]
fn two_quick_enters_open_the_row(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    p.type_name("my");
    p.cx.simulate_keystrokes("down enter enter");
    assert_eq!(picked(&p.answer()), "my jaw.stl");
}

/// Tab completes the first name, or the row the arrows are on, and Undo takes it back.
#[gpui::test]
fn tab_completes_the_name(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    p.type_name("jaw l");
    p.keys("tab");
    assert_eq!(p.name(), "jaw lower.stl");
    let input = p.session().name_input.clone();
    let focused = |p: &mut Picker<'_>| {
        p.cx.update(|window, cx| input.focus_handle(cx).is_focused(window))
    };
    assert!(focused(&mut p));
    p.keys("ctrl-z");
    assert_eq!(p.name(), "jaw l");
    p.type_name("jaw");
    p.keys("down down down tab");
    assert_eq!(p.name(), "jaw.obj");
}

/// Esc closes the names offered and leaves the rest as it is; the next one closes the window.
#[gpui::test]
fn escape_closes_the_names_first(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    p.type_name("jaw");
    p.keys("down escape");
    assert!(p.offers().is_empty());
    assert!(!p.closed());
    assert_eq!(p.name(), "jaw");
    assert_eq!(p.list().len(), 4);
    p.cx.simulate_input(" l");
    assert_eq!(p.offers(), ["jaw lower.stl"], "typing goes on");
    p.keys("escape escape");
    assert!(!p.answer().ok);
}

/// Without a row chosen, Enter opens what the box holds, as before.
#[gpui::test]
fn enter_without_a_row_opens_what_is_typed(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    p.type_name("jaws");
    p.keys("enter");
    p.wait("the error", |p| p.session().error.borrow().is_some());
    assert!(!p.closed());
    assert_eq!(p.name(), "jaws", "no such file");
    p.type_name("arch.stl");
    p.keys("enter");
    assert_eq!(picked(&p.answer()), "arch.stl");
}

/// A click on a name offered fills the box, which keeps the keyboard.
#[gpui::test]
fn a_click_takes_the_name(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    p.type_name("jaw");
    p.press("picker-name-3");
    assert_eq!(p.name(), "my jaw.stl");
    assert!(p.offers().is_empty());
    assert_eq!(p.list().len(), 4, "the list as it was typed for");
    p.keys("enter");
    assert_eq!(picked(&p.answer()), "my jaw.stl");
}

/// A folder of the names typed is gone into, and its whole list shows.
#[gpui::test]
fn another_folder_shows_its_whole_list(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    p.type_name("ol");
    p.keys("tab");
    assert_eq!(p.name(), "old");
    p.keys("enter");
    p.wait("the folder", |p| p.list() == ["inside jaw.stl"]);
    assert_eq!(p.name(), "");
    // Back, with a name being typed: the list closes, the name stays.
    p.type_name("xy");
    assert!(p.list().is_empty());
    let (view, root) = (p.pane_entity(), p.root.clone());
    view.update(p.cx, |v, cx| v.navigate(root, NavKind::New, cx));
    p.wait("the first folder", |p| p.list().len() == 6);
    assert!(p.offers().is_empty());
    assert_eq!(p.name(), "xy");
}

/// The names offered go with their folder at once, not when the next one is listed.
#[gpui::test]
fn the_names_offered_go_with_the_folder(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    p.type_name("jaw");
    let (view, to) = (p.pane_entity(), p.root.join("old"));
    view.update(p.cx, |v, cx| v.navigate(to, NavKind::New, cx));
    p.wait("closed", |p| p.offers().is_empty());
    p.wait("the folder", |p| p.list() == ["inside jaw.stl"]);
}

/// Another tab: the one left has its whole list again, and nothing is offered from it.
#[gpui::test]
fn another_tab_leaves_nothing_behind(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    let first = p.pane_entity();
    let to = p.root.join("old");
    p.ws.clone().update_in(p.cx, |ws, window, cx| {
        ws.open_tab(to, 1, false, window, cx);
    });
    p.type_name("jaw");
    assert_eq!(p.list().len(), 4);
    p.ws.clone()
        .update_in(p.cx, |ws, window, cx| ws.activate(1, window, cx));
    p.wait("the other tab", |p| p.list() == ["inside jaw.stl"]);
    assert!(p.offers().is_empty());
    assert_eq!(first.update(p.cx, |v, _| view_names(v)).len(), 6);
    assert_eq!(p.name(), "jaw");
}

/// A name clicked in the list goes in the box and nothing else: the whole list stays, and nothing
/// is offered. In a narrowed list it stays narrowed, so the row doesn't move under a double click.
#[gpui::test]
fn a_clicked_name_does_not_narrow(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    p.click_row("jaw.obj");
    assert_eq!(p.name(), "jaw.obj");
    assert_eq!(p.list().len(), 6);
    assert!(p.offers().is_empty());

    // Typed over: the item is no longer selected, and that doesn't touch the name.
    p.type_name("my");
    assert_eq!(p.name(), "my");
    assert!(p.pane(|v| v.selection_with_kind().is_empty()));
    assert_eq!(p.list(), ["my jaw.stl"]);
    p.click_row("my jaw.stl");
    assert_eq!(p.name(), "my jaw.stl");
    assert_eq!(p.list(), ["my jaw.stl"]);
    p.focus_box();
    p.keys("ctrl-a backspace");
    assert_eq!(p.list().len(), 6);
    p.click_row("my jaw.stl");
    assert_eq!(p.name(), "my jaw.stl", "clicked again, it is back");
}

/// Several files selected, and some of them no longer shown by what is typed.
#[gpui::test]
fn a_shrinking_selection_leaves_the_name_alone(cx: &mut TestAppContext) {
    let mut p = picker(
        cx,
        Request {
            multi: true,
            ..stl(Mode::Open)
        },
    );
    let view = p.pane_entity();
    view.update(p.cx, |v, cx| {
        v.selection
            .select_names(["arch.stl", "jaw.obj"].map(Arc::from));
        cx.notify();
    });
    p.cx.run_until_parked();
    assert_eq!(p.name(), "\"arch.stl\" \"jaw.obj\"");
    p.focus_box();
    p.keys("ctrl-a");
    for (typed, held) in [("j", "j"), ("a", "ja"), ("w", "jaw")] {
        p.cx.simulate_input(typed);
        p.cx.run_until_parked();
        assert_eq!(p.name(), held);
    }
}

/// Paths, names in quotes and wildcards are no name to look for.
#[gpui::test]
fn paths_and_wildcards_leave_the_list_whole(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    for typed in [
        "*.stl",
        "jaw?",
        "..",
        r"old\",
        r"C:\",
        "\"jaw.obj\" \"arch.stl\"",
    ] {
        p.type_name("jaw");
        assert_eq!(p.list().len(), 4);
        p.type_name(typed);
        assert_eq!(p.list().len(), 6, "{typed}");
        assert!(p.offers().is_empty(), "{typed}");
    }
}

/// A Save window opens with the name the app suggests, which narrows nothing. Typing does, and a
/// name offered is saved over the file it stands for, its type left out of the box or not.
#[gpui::test]
fn saving_with_the_type_left_out(cx: &mut TestAppContext) {
    show_types(cx, false);
    let mut p = picker(
        cx,
        Request {
            file_name: "jaw.obj".to_owned(),
            ..stl(Mode::Save)
        },
    );
    assert_eq!(p.name(), "jaw");
    assert_eq!(p.list().len(), 6);
    assert!(p.offers().is_empty());
    p.type_name("jaw");
    assert_eq!(p.name(), "jaw");
    p.type_name("ja");
    assert_eq!(p.offers(), ["jaw sets", "jaw lower", "jaw", "my jaw"]);
    p.keys("down down enter");
    assert_eq!(p.name(), "jaw lower");
    assert!(!p.closed());
    p.keys("enter");
    p.wait("to ask", |p| p.session().overwrite_open());
    p.keys("escape");
    assert!(!p.session().overwrite_open() && !p.closed());

    // The other file of that name: its own type, not the first one of the filter.
    p.type_name("ja");
    p.keys("down down down enter enter");
    p.wait("to ask", |p| p.session().overwrite_open());
    p.press("picker-overwrite-confirm");
    assert_eq!(picked(&p.answer()), "jaw.obj");
}

/// With the types shown, the box and the names offered have them.
#[gpui::test]
fn saving_with_the_type_shown(cx: &mut TestAppContext) {
    show_types(cx, true);
    let mut p = picker(cx, stl(Mode::Save));
    p.type_name("jaw l");
    assert_eq!(p.offers(), ["jaw lower.stl"]);
    // A new name: nothing goes with it, and it is saved as typed.
    p.type_name("new one");
    assert!(p.offers().is_empty());
    p.keys("enter");
    assert_eq!(picked(&p.answer()), "new one.stl");
}

/// Another type of file chosen changes the end of a name typed whole; the list goes along.
#[gpui::test]
fn the_list_follows_a_name_whose_type_changes(cx: &mut TestAppContext) {
    show_types(cx, true);
    let mut p = picker(
        cx,
        Request {
            filter_index: 2,
            ..stl(Mode::Save)
        },
    );
    p.type_name("jaw.stl");
    p.press("picker-filter-trigger");
    p.press("picker-filter-opt-2");
    assert_eq!(p.name(), "jaw.obj");
    assert_eq!(p.list(), ["jaw.obj"]);
}

/// "New folder" with a name typed that would hide it: the whole list is back, and the new folder
/// is being renamed. The name to save stays in the box.
#[gpui::test]
fn a_new_folder_shows_whatever_is_typed(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Save));
    wait_watcher(&p.fs, &p.root);
    p.type_name("case 12");
    assert!(p.list().is_empty());
    p.focus_list();
    p.cx.dispatch_action(crate::explorer::NewFolder);
    p.wait("its rename", |p| p.pane(|v| v.renaming.is_some()));
    assert_eq!(p.list().len(), 7);
    assert_eq!(p.name(), "case 12");
}

/// A window for a folder offers folders, and answers with the one typed, not with one that was
/// selected before.
#[gpui::test]
fn a_folder_window_offers_folders(cx: &mut TestAppContext) {
    let folders = ["jaw", "jaw sets", "my jaw", "old"];
    let mut p = picker_of(cx, any(Mode::Folder), &folders, FILES);
    p.click_row("jaw sets");
    assert_eq!(p.name(), "jaw sets");
    p.type_name("ja");
    assert_eq!(p.list(), ["jaw", "jaw sets", "my jaw"]);
    assert_eq!(p.offers(), ["jaw", "jaw sets", "my jaw"]);
    p.keys("down enter");
    assert_eq!(p.name(), "jaw");
    p.keys("enter");
    assert_eq!(picked(&p.answer()), "jaw");
}

/// What an input method is still composing isn't looked for; what it hands over is.
#[gpui::test]
fn a_composition_counts_once_it_is_done(cx: &mut TestAppContext) {
    let mut p = picker_of(cx, any(Mode::Open), &[], &["報告.txt", "jaw.stl"]);
    p.type_name("");
    let input = p.session().name_input.clone();
    for typed in ["b", "ba", "bao"] {
        input.update_in(p.cx, |input, window, cx| {
            input.replace_and_mark_text_in_range(None, typed, None, window, cx);
        });
        p.cx.run_until_parked();
        assert_eq!(p.list().len(), 2, "{typed}");
        assert!(p.offers().is_empty(), "{typed}");
        assert_eq!(p.name(), typed);
    }
    input.update_in(p.cx, |input, window, cx| {
        input.replace_text_in_range(None, "報", window, cx);
    });
    p.cx.run_until_parked();
    assert_eq!(p.list(), ["報告.txt"]);
    assert_eq!(p.offers(), ["報告.txt"]);
}

/// The keyboard gone from the box, the names offered go too. So does the window with them open.
#[gpui::test]
fn the_names_go_with_the_keyboard(cx: &mut TestAppContext) {
    let mut p = picker(cx, stl(Mode::Open));
    p.type_name("jaw");
    assert_eq!(p.offers().len(), 4);
    p.focus_list();
    assert!(p.offers().is_empty());
    assert_eq!(p.list().len(), 4);

    p.type_name("ja");
    assert!(!p.offers().is_empty());
    p.press("picker-cancel");
    assert!(!p.answer().ok);
}

/// More files than are filtered on the spot: the list comes from the background and ends up right,
/// whatever was typed meanwhile, and the names are offered at once.
#[gpui::test]
fn a_large_folder(cx: &mut TestAppContext) {
    let files: Vec<String> = (0..12_000)
        .map(|n| format!("scan {n:05} jaw.stl"))
        .collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let mut p = picker_of(cx, stl(Mode::Save), &[], &files);
    p.focus_box();
    p.cx.simulate_input("1");
    p.cx.simulate_input("1");
    p.cx.simulate_input("99");
    assert_eq!(p.offers().len(), 8);
    p.wait("the list", |p| p.list().len() == 12);
    assert!(p.list().iter().all(|n| n.contains("1199")));
    assert_eq!(p.name(), "1199");
    p.keys("ctrl-a backspace");
    assert_eq!(p.list().len(), 12_000);
}

/// The File name box has the keyboard as the window opens, with the suggested name selected, so
/// it can be typed right away; in a folder window the list has it.
#[gpui::test]
fn the_name_box_has_the_keyboard_at_first(cx: &mut TestAppContext) {
    for (mode, in_box) in [
        (Mode::Open, true),
        (Mode::Save, true),
        (Mode::Folder, false),
    ] {
        let req = Request {
            file_name: if mode == Mode::Save {
                "bite.stl".into()
            } else {
                String::new()
            },
            ..stl(mode)
        };
        let p = picker(cx, req);
        p.cx.run_until_parked();
        let input = p.session().name_input.clone();
        let focused =
            p.cx.update(|window, cx| input.focus_handle(cx).is_focused(window));
        assert_eq!(focused, in_box, "{mode:?}");
        if mode == Mode::Save {
            p.cx.simulate_input("x");
            assert_eq!(p.name(), "x.stl");
        }
        p.cx.update(|window, _| window.remove_window());
        p.cx.run_until_parked();
    }
}

/// A name typed without its type opens the file the list shows under that name, whatever dots
/// are in it.
#[gpui::test]
fn a_name_without_its_type_opens_the_file(cx: &mut TestAppContext) {
    let mut p = picker_of(
        cx,
        stl(Mode::Open),
        &[],
        &["C.Case1.stl", "C.Case12.stl", "C.Case1.txt"],
    );
    p.type_name("c.case1");
    p.keys("enter");
    assert!(picked(&p.answer()).ends_with("C.Case1.stl"));
}

/// Arke started again while an Open window is up opens a window of its own: the Open window is the
/// calling program's, and a tab added there looked as if nothing had opened.
#[gpui::test]
fn arke_opens_beside_an_open_window(cx: &mut TestAppContext) {
    let p = picker(cx, stl(Mode::Open));
    let services = Services {
        fs: Arc::clone(&p.fs) as Arc<dyn arke_core::fs::Fs>,
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    let root = p.root.clone();
    let asked = crate::instance::OpenRequest {
        path: Some(root),
        bench: None,
        bench_out: None,
        launched_unix_ms: 0,
        page: None,
        new_window: false,
        from_handler: false,
    };
    p.cx.cx.update(|cx| {
        assert!(crate::open_request::handle_open(
            cx,
            &services,
            asked,
            Instant::now()
        ));
    });
    p.cx.run_until_parked();
    assert_eq!(p.ws.read_with(p.cx, |ws, _| ws.tab_count()), 1);
    let windows = p.cx.windows();
    let windows = windows
        .iter()
        .filter(|w| w.downcast::<Workspace>().is_some());
    assert_eq!(windows.count(), 2);
}
