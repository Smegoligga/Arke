//! A word beside a name that says something about it ("New").

use gpui::{App, SharedString, StyleRefinement, Window, div, prelude::*};

use crate::theme;

/// A label after a name: a pill in the accent's wash with accent text, smaller than the name so
/// it doesn't compete with it. Only a mark: nothing happens when it is clicked.
#[derive(IntoElement)]
#[must_use]
pub struct Badge {
    text: SharedString,
    refine: StyleRefinement,
}

impl Badge {
    /// A badge reading `text`.
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            refine: StyleRefinement::default(),
        }
    }
}

impl Styled for Badge {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl RenderOnce for Badge {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self { text, refine } = self;
        let mut el = div()
            .flex_none()
            .px(theme::s_6())
            .rounded(theme::R_FULL)
            .bg(theme::signal_wash())
            .text_size(theme::fs_11())
            .font_weight(theme::FW_STRONG)
            .text_color(theme::signal())
            .whitespace_nowrap()
            .child(text);
        el.style().refine(&refine);
        el
    }
}
