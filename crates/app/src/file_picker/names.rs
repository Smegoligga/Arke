//! Typing in the picker window's File name box: the list shows only the names that go with what
//! is typed ([`Explorer::narrow_to_name`]), and the first few of them are offered in a drop-down,
//! as Windows' own window does.
//!
//! - Only the user's own typing starts either. A name the app suggested, one put there by a click
//!   on a file or by picking an offer changes nothing in the list ([`NameBox::put`] notes it).
//! - Paths, several names in quotes and wildcards aren't names: the whole list stays, and Enter
//!   does with them what it always did.
//! - The drop-down has the path bar's look and keys: Up and Down move, Enter or a click puts the
//!   row's name in the box, Tab completes, Esc closes it. The keyboard stays in the box, so typing
//!   goes on. It opens above the box, like the other lists of the bar, which ends the window.
//! - The offers belong to the folder they were made in. Another folder or tab closes them, and a
//!   tab left gets its whole list back ([`follow`]).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use arke_core::Entry;
use gpui::{
    AnyElement, App, Bounds, Context, MouseButton, MouseDownEvent, Pixels, SharedString,
    WeakEntity, Window, anchored, canvas, deferred, div, point, prelude::*, px,
};

use super::{HiddenType, PickSession, hidden_types, show_as};
use crate::components::{MenuRow, field};
use crate::explorer::{Explorer, PathAccept, PathDown, PathUp, entry_icon, menu_panel, next_row};
use crate::text_input::Confirm;
use crate::theme;
use crate::workspace::Workspace;

/// The File name box of a picker window, past its text input.
#[derive(Default)]
pub(super) struct NameBox {
    /// The text the box is known to hold, put there or typed: only another one is typing.
    known: RefCell<String>,
    /// The pane whose list what is typed narrows.
    pane: RefCell<Option<WeakEntity<Explorer>>>,
    offers: RefCell<Option<Offers>>,
    /// The last Enter picked an offer: while it is held down, its repeats don't save or open it.
    picked: Cell<bool>,
    /// Where the box was last laid out (the offers line up with it).
    bounds: Rc<Cell<Bounds<Pixels>>>,
}

/// The names offered. Never empty.
struct Offers {
    /// The folder they are in.
    dir: Option<PathBuf>,
    /// Each as the box shows it, with its item.
    rows: Vec<(String, Entry)>,
    /// The row the arrow keys are on.
    at: Option<usize>,
}

impl NameBox {
    /// `text` goes in the box, and not from the user's typing.
    pub(super) fn put(&self, text: &str) {
        text.clone_into(&mut self.known.borrow_mut());
        self.close();
    }

    /// Closes the offers; `true` if they were open.
    pub(super) fn close(&self) -> bool {
        self.offers.borrow_mut().take().is_some()
    }
}

/// `text` as one plain name to look for: `None` for a path, names in quotes, a wildcard, and
/// whatever else no file name has.
fn plain_name(text: &str) -> Option<&str> {
    let name = text.trim();
    let plain = !matches!(name, "" | "." | "..")
        && !name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']);
    plain.then_some(name)
}

/// The text of the box changed by the user's hand.
pub(super) fn typed(ws: &Workspace, s: &PickSession, cx: &mut Context<Workspace>) {
    // Without what an input method is still composing, as in the search box.
    let text = s.name_input.read(cx).committed_text();
    if *s.names.known.borrow() == text {
        return;
    }
    s.names.put(&text);
    s.names.picked.set(false);
    let view = ws.active_view().clone();
    let name = plain_name(&text).filter(|_| ws.shows_list());
    view.update(cx, |v, cx| v.narrow_to_name(name.unwrap_or(""), cx));
    *s.names.pane.borrow_mut() = Some(view.downgrade());
    if text.trim().is_empty() || !view.read(cx).typed_name().is_empty() {
        // The same item selected again puts its name back in the box.
        s.last_selection.borrow_mut().clear();
    }
    if name.is_some() {
        // Nothing is selected any more, which says nothing about the name.
        let key = (view.entity_id(), view.read(cx).selection_revision());
        s.last_sel_key.set(Some(key));
        let types = hidden_types(&s.req, cx);
        let label = |entry: &Entry| match types.as_deref() {
            _ if entry.is_dir_like() => entry.shown_name().to_owned(),
            Some(types) => HiddenType::of(&entry.name, types)
                .map_or_else(|| entry.name.to_string(), |h| h.shown),
            None => entry.name.to_string(),
        };
        let pane = view.read(cx);
        let rows = pane.names_for(name.unwrap_or(""), label);
        if !rows.is_empty() {
            *s.names.offers.borrow_mut() = Some(Offers {
                dir: pane.display_path().map(Path::to_path_buf),
                rows,
                at: None,
            });
        }
    }
    cx.notify();
}

/// After a type of file was chosen that changed the name typed from `old` to `new`: the list goes
/// on showing what goes with it.
pub(super) fn retyped(ws: &Workspace, old: &str, new: &str, cx: &mut App) {
    let view = ws.active_view();
    if view.read(cx).typed_name() == old.trim() {
        let name = plain_name(new).unwrap_or("");
        view.update(cx, |v, cx| v.narrow_to_name(name, cx));
    }
}

/// The active pane, its folder or its selection may be another now.
pub(super) fn follow(ws: &Workspace, s: &PickSession, cx: &mut App) {
    let view = ws.active_view();
    let left = s
        .names
        .pane
        .borrow_mut()
        .take_if(|pane| pane.entity_id() != view.entity_id());
    if let Some(pane) = left {
        let _ = pane.update(cx, |v, cx| v.narrow_to_name("", cx));
        s.names.close();
    }
    let here = view.read(cx).display_path();
    let elsewhere = |offers: &mut Offers| offers.dir.as_deref() != here;
    s.names.offers.borrow_mut().take_if(elsewhere);
}

/// Enter in the box: puts the name of the row the arrow keys are on there. `false` when there is
/// none, and Enter opens or saves what the box holds.
pub(super) fn enter(s: &PickSession, cx: &mut Context<Workspace>) -> bool {
    let at = s.names.offers.borrow().as_ref().and_then(|o| o.at);
    s.names.picked.set(at.is_some());
    let Some(at) = at else {
        return false;
    };
    pick(s, at, cx);
    true
}

/// Puts the name offered in row `ix` in the box, and closes the list.
fn pick(s: &PickSession, ix: usize, cx: &mut Context<Workspace>) {
    let Some(offers) = s.names.offers.take() else {
        return;
    };
    let Some((_, entry)) = offers.rows.get(ix) else {
        return;
    };
    let name = entry.name.to_string();
    // A folder has no type to leave out.
    let types = hidden_types(&s.req, cx).filter(|_| !entry.is_dir_like());
    let (shown, hidden) = show_as(name, types.as_deref());
    *s.hidden_type.borrow_mut() = hidden;
    s.names.put(&shown);
    s.cancel_pending_accept();
    s.error.borrow_mut().take();
    // Completes what was typed: Ctrl+Z takes it back to that.
    s.name_input
        .update(cx, |input, cx| input.replace_text(shown, cx));
    cx.notify();
}

/// Up or Down with the offers open.
fn step(ws: &Workspace, forward: bool, cx: &mut Context<Workspace>) {
    if let Some(s) = ws.picker()
        && let Some(offers) = s.names.offers.borrow_mut().as_mut()
    {
        offers.at = Some(next_row(offers.at, offers.rows.len(), forward));
        cx.notify();
    }
}

/// The box, and the offers over it while there are any. `label` is its name.
pub(super) fn render(
    s: &PickSession,
    label: SharedString,
    window: &Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let bounds = Rc::clone(&s.names.bounds);
    // The offers line up with the box: draw once more when it moves or resizes.
    let measure = canvas(
        move |b, window, _| {
            if bounds.replace(b) != b {
                window.refresh();
            }
        },
        |_, (), _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full();
    let list = render_offers(s, label, cx);
    div()
        .relative()
        .flex()
        .flex_1()
        .min_w_0()
        .child(field(&s.name_input, window, cx).flex_1().min_w_0())
        .child(measure)
        // Only while the key is dispatched can its repeats be told from another press.
        .capture_action(cx.listener(|ws, _: &Confirm, window, cx| {
            if window.key_event_is_held() && ws.picker().is_some_and(|s| s.names.picked.get()) {
                cx.stop_propagation();
            }
        }))
        // Up, Down and Tab are the list's only while it is open.
        .when_some(list, |d, list| {
            d.key_context("NameOffers")
                .on_action(cx.listener(|ws, _: &PathUp, _, cx| step(ws, false, cx)))
                .on_action(cx.listener(|ws, _: &PathDown, _, cx| step(ws, true, cx)))
                .on_action(cx.listener(|ws, _: &PathAccept, _, cx| {
                    if let Some(s) = ws.picker() {
                        let at = s.names.offers.borrow().as_ref().and_then(|o| o.at);
                        pick(s, at.unwrap_or(0), cx);
                    }
                }))
                .child(list)
        })
        .into_any_element()
}

fn render_offers(
    s: &PickSession,
    label: SharedString,
    cx: &mut Context<Workspace>,
) -> Option<AnyElement> {
    let offers = s.names.offers.borrow();
    let offers = offers.as_ref()?;
    let rows = offers.rows.iter().enumerate().map(|(ix, (name, entry))| {
        let highlighted = offers.at == Some(ix);
        MenuRow::new(("picker-name", ix), name.clone())
            .icon_element(entry_icon(entry, theme::icon()))
            .highlighted(highlighted)
            .into_div()
            // The keys stay in the box: a screen reader reads the row the arrows are on.
            .when(highlighted, gpui::StatefulInteractiveElement::a11y_focus_override)
            // On the press, before it takes the keyboard from the box, which closes the list.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |ws, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if let Some(s) = ws.picker() {
                        pick(s, ix, cx);
                    }
                }),
            )
    });
    let target = s.names.bounds.get();
    let panel = menu_panel("picker-names")
        .debug_selector(|| "picker-names".to_owned())
        .aria_label(label)
        .w(target.size.width)
        .children(rows)
        .on_mouse_down_out(cx.listener(|ws, _: &MouseDownEvent, _, cx| {
            if ws.picker().is_some_and(|s| s.names.close()) {
                cx.notify();
            }
        }));
    let list = anchored()
        .attach(target, gpui::Anchor::TopLeft)
        .anchor(gpui::Anchor::BottomLeft)
        .offset(point(px(0.), -theme::s_4()))
        .snap_to_window_with_margin(theme::s_8())
        .child(panel);
    Some(deferred(list).with_priority(2).into_any_element())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_name_is_looked_for() {
        assert_eq!(plain_name(" jaw 2.stl "), Some("jaw 2.stl"));
        assert_eq!(plain_name("!new"), Some("!new"));
        for other in [
            "",
            "  ",
            ".",
            "..",
            r"C:\",
            "C:",
            r"sub\",
            "sub/jaw",
            "*.stl",
            "jaw?",
            "\"a\" \"b\"",
        ] {
            assert_eq!(plain_name(other), None, "{other}");
        }
    }
}
