//! Fork satellite module for `Explorer`: the search box beside the path. With the search in the
//! path box (tabs in the title bar, and the Open / Save windows; `explorer/top_bar.rs`) a path
//! that leaves the pane row's slot room gets a search box of its own after it, as wide as that
//! room up to a maximum. A longer path takes the room back first; once less than a usable box is
//! left, the path box holds the search again, behind its magnifier.
//!
//! The room is the slot's, which doesn't depend on what is drawn in it, so the split settles on
//! the frame that measures it.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{AnyElement, Context, Pixels, Window, canvas, div, prelude::*, px};

use super::Explorer;
use super::layout;
use crate::theme;

/// The width of the pane row's slot for the path and the search, as laid out last.
#[derive(Clone, Default)]
pub(super) struct SideRoom(Rc<Cell<Pixels>>);

impl SideRoom {
    /// The slot's width; zero before it was laid out.
    pub(super) fn get(&self) -> Pixels {
        self.0.get()
    }

    /// Records the slot it is drawn in, whose element must be `relative`; draws once more when
    /// the width changed.
    fn measure(&self) -> AnyElement {
        let room = Rc::clone(&self.0);
        canvas(
            move |b, window, _| {
                if room.replace(b.size.width) != b.size.width {
                    window.on_next_frame(|window, _| window.refresh());
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full()
        .into_any_element()
    }
}

impl Explorer {
    /// How wide the search box beside the path is now; `None` while it isn't there: the search is
    /// in the title row, the bar is Home's, or the path needs the room. The tag of search results
    /// doesn't count as the path's (levels fold for it), so typing never takes the box away.
    pub(super) fn side_search(&self, window: &Window, cx: &gpui::App) -> Option<Pixels> {
        if !self.display.search_in_path || self.path_bar.on_home() {
            return None;
        }
        let state = self.search_box_state(window, cx);
        layout::side_search_width(
            self.path_bar.room.get(),
            self.path_width(window) + theme::s_4(),
            state,
            self.search_content_width(window, cx),
        )
    }

    /// The path slot's parts in a row: the path bar, and the search box after it when it has room
    /// there ([`Self::side_search`]).
    pub(super) fn beside_search(
        &mut self,
        path: AnyElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let search = self.side_search(window, cx).map(|width| {
            self.sync_search_placeholder(width, window, cx);
            let state = self.search_box_state(window, cx);
            self.render_filter_box(state, width, false, window, cx)
                .into_any_element()
        });
        div()
            .relative()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .items_center()
            .gap(theme::s_4())
            .child(self.path_bar.room.measure())
            .child(path)
            .children(search)
            .into_any_element()
    }
}
