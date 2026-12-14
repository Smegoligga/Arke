//! Arke's mark in the UI: 16 px at the top of the sidebar and a larger one on the About page.
//!
//! The mark is multi-color, so it is a PNG (`cargo run -p genicon` renders it from the SVGs at 2x)
//! rather than an SVG drawn as a one-color mask like the UI icons.

use std::sync::{Arc, LazyLock};

use gpui::{AnyElement, Image, ImageFormat, IntoElement, Styled, img};

use crate::theme;

static SMALL: LazyLock<Arc<Image>> =
    LazyLock::new(|| png(include_bytes!("../assets/brand/arke-32.png")));
static LARGE: LazyLock<Arc<Image>> =
    LazyLock::new(|| png(include_bytes!("../assets/brand/arke-96.png")));

fn png(bytes: &'static [u8]) -> Arc<Image> {
    Arc::new(Image::from_bytes(ImageFormat::Png, bytes.to_vec()))
}

/// 16 px Arke mark PNG, for the logo menu trigger in the sidebar top row, rail, and title bar.
pub(crate) fn mark_icon() -> impl IntoElement {
    img(SMALL.clone()).size(theme::icon())
}

/// About page mark, shown next to the app name and version.
pub(crate) fn about_mark() -> AnyElement {
    img(LARGE.clone())
        .size(crate::theme::scaled_px(56.))
        .flex_none()
        .into_any_element()
}
