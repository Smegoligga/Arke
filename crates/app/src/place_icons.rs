//! Sidebar and place icons on screen: renders [`crate::place_art`] SVGs at exact display pixels
//! and caches them in GPU memory, mirroring [`crate::file_icons`].

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{AnyElement, App, Global, Pixels, RenderImage, SvgSize, Window, img, prelude::*, size};

use crate::assets::Icon;
use crate::place_art::{PlaceArt, PlaceTone};
use crate::theme;

/// Icons up to 17 px (at 100% scale: 16 px sidebar rows, path bar, palette) take the pixel-grid
/// `16×16` small form; Favorites tiles (18–20 px) and Home cards take the beveled `48×48` form.
const SMALL_UP_TO: f32 = 17.;
/// Maximum cached bitmaps kept before dropping unused sizes out of GPU memory.
const KEPT: usize = 256;

type Key = (PlaceArt, PlaceTone, bool, i32);

#[derive(Default)]
struct Drawn(HashMap<Key, Arc<RenderImage>>);

impl Global for Drawn {}

/// Renders `art` with its curated default hue at `side` logical pixels.
pub(crate) fn icon(art: PlaceArt, side: Pixels) -> AnyElement {
    icon_toned(art, PlaceTone::Default, side)
}

/// Renders `art` with an explicit `tone` override (e.g. a tag or collection's `TagColor`).
pub(crate) fn icon_toned(art: PlaceArt, tone: PlaceTone, side: Pixels) -> AnyElement {
    let small = side <= theme::scaled_px(SMALL_UP_TO);
    img(move |window: &mut Window, cx: &mut App| {
        let px = (f32::from(side) * window.scale_factor()).round().max(1.) as i32;
        drawn((art, tone, small, px), window, cx).map(Ok)
    })
    .size(side)
    .flex_none()
    .into_any_element()
}

/// Renders the redesigned pastel place artwork corresponding to `icon`, when one exists.
pub(crate) fn for_icon(icon_kind: Icon, side: Pixels) -> Option<AnyElement> {
    PlaceArt::from_icon(icon_kind).map(|art| icon(art, side))
}

/// Resolves the pastel icon for a sidebar section header, giving `This PC` a dedicated workstation
/// icon distinct from individual drives, and giving fork catalog headers their dedicated art.
pub(crate) fn for_section_header(id: &str, icon_kind: Icon, side: Pixels) -> Option<AnyElement> {
    let art = match (id, icon_kind) {
        ("this-pc-header", _) => PlaceArt::ThisPc,
        ("catalog-tags-header", _) => PlaceArt::Tag,
        ("catalog-cols-header", _) => PlaceArt::Collections,
        ("catalog-offline-header", _) => PlaceArt::OfflineDrive,
        _ => PlaceArt::from_icon(icon_kind)?,
    };
    Some(icon(art, side))
}

fn drawn(key: Key, window: &mut Window, cx: &mut App) -> Option<Arc<RenderImage>> {
    if let Some(image) = cx.default_global::<Drawn>().0.get(&key) {
        return Some(Arc::clone(image));
    }
    let (art, tone, small, px) = key;
    let renderer = cx.svg_renderer();
    let side = gpui::DevicePixels(px);
    let image = renderer
        .parse_svg(crate::place_art::svg(art, tone, small).as_bytes())
        .and_then(|svg| renderer.render_parsed(&svg, SvgSize::ExactSize(size(side, side))))
        .inspect_err(|err| log::warn!("place icon {art:?} ({tone:?}): {err}"))
        .ok()?;
    let kept = &mut cx.default_global::<Drawn>().0;
    let old = if kept.len() >= KEPT {
        std::mem::take(kept)
    } else {
        HashMap::new()
    };
    kept.insert(key, Arc::clone(&image));
    for (_, image) in old {
        cx.drop_image(image, Some(window));
    }
    Some(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn every_place_icon_parses_and_renders(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        for &art in crate::place_art::ALL {
            for (small, px) in [(true, 16), (false, 48)] {
                let svg_text = crate::place_art::svg(art, PlaceTone::Default, small);
                let side = gpui::DevicePixels(px);
                let parsed = renderer
                    .parse_svg(svg_text.as_bytes())
                    .unwrap_or_else(|err| {
                        panic!("parse_svg failed for {art:?} small={small}: {err}")
                    });
                renderer
                    .render_parsed(&parsed, SvgSize::ExactSize(size(side, side)))
                    .unwrap_or_else(|err| {
                        panic!("render_parsed failed for {art:?} small={small}: {err}")
                    });
            }
        }
    }
}
