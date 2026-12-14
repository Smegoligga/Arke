//! Sidebar and place icons in Arke's soft pastel layered flat style (`file_art` sibling).
//!
//! Each place icon shares the exact OKLCH tone ladder and visual grammar of [`crate::file_art`]:
//! soft pastel flat shapes (`{body}`), darker depth / structural layers (`{deep}`, `{mid}`), a
//! subtle lit upper bevel (`{lip}`), crisp inner glyphs (`{ink}`), and no harsh outlines. Every
//! icon ships in two forms under `assets/places/`: a pixel-snapped `16×16` small form (`*-s.svg`)
//! for sidebar rows and path bars, and a richly beveled `48×48` large form (`*-l.svg`) for
//! Favorites tiles and Home cards.

use crate::assets::Icon;
use crate::theme;

macro_rules! places {
    ($($variant:ident => $name:literal),* $(,)?) => {
        /// A redesigned pastel flat sidebar/place icon.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[expect(missing_docs, reason = "each variant names its SVG asset under assets/places")]
        pub enum PlaceArt {
            $($variant),*
        }

        const fn template(art: PlaceArt, small: bool) -> &'static str {
            match (art, small) {
                $(
                    (PlaceArt::$variant, true) => include_str!(concat!("../assets/places/", $name, "-s.svg")),
                    (PlaceArt::$variant, false) => include_str!(concat!("../assets/places/", $name, "-l.svg")),
                )*
            }
        }

        /// Every place artwork variant (used by tests and visual inspection).
        pub const ALL: &[PlaceArt] = &[$(PlaceArt::$variant),*];
    };
}

places![
    Home => "home",
    Pin => "pin",
    Desktop => "desktop",
    Downloads => "downloads",
    Documents => "documents",
    Pictures => "pictures",
    Music => "music",
    Videos => "videos",
    User => "user",
    Cloud => "cloud",
    ThisPc => "this_pc",
    Drive => "drive",
    NetDrive => "net_drive",
    Network => "network",
    RecycleBin => "recycle_bin",
    Shelf => "shelf",
    Phone => "phone",
    Terminal => "terminal",
    Tag => "tag",
    Collections => "collections",
    CollectionManual => "collection_manual",
    CollectionSmart => "collection_smart",
    OfflineDrive => "offline_drive",
    Duplicates => "duplicates",
];

/// Optional hue override for dynamically colored catalog items (tags and collections).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PlaceTone {
    /// Use the icon's built-in hue from [`default_hue`].
    #[default]
    Default,
    /// Red tag / collection hue.
    Red,
    /// Orange tag / collection hue.
    Orange,
    /// Warm amber / yellow tag / collection hue.
    Amber,
    /// Green tag / collection hue.
    Green,
    /// Teal tag / collection hue.
    Teal,
    /// Blue tag / collection hue.
    Blue,
    /// Purple tag / collection hue.
    Purple,
    /// Neutral slate gray tag / collection hue.
    Gray,
}

impl PlaceTone {
    /// Maps a catalog `TagColor::key()` string (`"red"`, `"orange"`, …) to its OKLCH tone.
    #[must_use]
    pub fn from_tag_key(key: &str) -> Self {
        match key {
            "red" => Self::Red,
            "orange" => Self::Orange,
            "amber" => Self::Amber,
            "green" => Self::Green,
            "teal" => Self::Teal,
            "purple" => Self::Purple,
            "gray" => Self::Gray,
            _ => Self::Blue,
        }
    }

    const fn hue_strength(self) -> Option<(f32, f32)> {
        Some(match self {
            Self::Default => return None,
            Self::Red => (22., 1.),
            Self::Orange => (48., 1.),
            Self::Amber => (82., 0.95),
            Self::Green => (148., 1.),
            Self::Teal => (182., 1.),
            Self::Blue => (252., 1.),
            Self::Purple => (302., 1.),
            Self::Gray => (250., 0.18),
        })
    }
}

impl PlaceArt {
    /// Maps a standard Arke [`Icon`] to its redesigned pastel place artwork, when one exists.
    #[must_use]
    pub const fn from_icon(icon: Icon) -> Option<Self> {
        Some(match icon {
            Icon::KfHome => Self::Home,
            Icon::Pin => Self::Pin,
            Icon::KfDesktop => Self::Desktop,
            Icon::KfDownload => Self::Downloads,
            Icon::KfDocuments => Self::Documents,
            Icon::KfPictures => Self::Pictures,
            Icon::KfMusic => Self::Music,
            Icon::KfVideos => Self::Videos,
            Icon::KfUser => Self::User,
            Icon::Cloud => Self::Cloud,
            Icon::Drive => Self::Drive,
            Icon::NetDrive => Self::NetDrive,
            Icon::Globe => Self::Network,
            Icon::Trash => Self::RecycleBin,
            Icon::Shelf => Self::Shelf,
            Icon::Phone => Self::Phone,
            Icon::Terminal => Self::Terminal,
            _ => return None,
        })
    }
}

/// Curated OKLCH `(hue, chroma_strength)` matching [`theme::place_tint`] and [`crate::file_art`].
const fn default_hue(art: PlaceArt) -> (f32, f32) {
    match art {
        PlaceArt::Home => (48., 1.),
        PlaceArt::Pin => (34., 0.95),
        PlaceArt::Desktop => (215., 1.),
        PlaceArt::Downloads => (145., 1.),
        PlaceArt::Documents => (258., 1.),
        PlaceArt::Pictures => (325., 1.),
        PlaceArt::Music => (180., 1.),
        PlaceArt::Videos => (10., 1.),
        PlaceArt::User => (295., 1.),
        PlaceArt::Cloud => (232., 1.),
        PlaceArt::ThisPc => (228., 0.62),
        PlaceArt::Drive => (248., 0.38),
        PlaceArt::NetDrive => (242., 0.68),
        PlaceArt::Network => (205., 0.85),
        PlaceArt::RecycleBin => (185., 0.38),
        PlaceArt::Shelf => (42., 0.80),
        PlaceArt::Phone => (225., 0.55),
        PlaceArt::Terminal => (250., 0.45),
        PlaceArt::Tag => (18., 0.95),
        PlaceArt::Collections => (275., 0.88),
        PlaceArt::CollectionManual => (258., 0.92),
        PlaceArt::CollectionSmart => (282., 0.92),
        PlaceArt::OfflineDrive => (258., 0.26),
        PlaceArt::Duplicates => (30., 0.92),
    }
}

/// Renders `art` as a complete full-color SVG, using the `16×16` small form or `48×48` large form.
#[must_use]
pub fn svg(art: PlaceArt, tone_override: PlaceTone, small: bool) -> String {
    let (hue, strength) = tone_override
        .hue_strength()
        .unwrap_or_else(|| default_hue(art));
    let mut rest = template(art, small);
    let mut out = String::with_capacity(rest.len() + 256);
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let Some(end) = rest.find('}') else { break };
        out.push_str(&tone(hue, strength, &rest[..end]));
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Exact OKLCH tone ladder shared with [`crate::file_art`], so sidebar icons sit at the same
/// perceptual lightness and saturation as file type icons across both light and dark themes.
fn tone(hue: f32, strength: f32, name: &str) -> String {
    let yellow = (70. ..120.).contains(&hue) && strength > 0.6;
    let (lightness, chroma) = match name {
        "ink" => (0.50, 0.115),
        "deep" => (0.64, 0.118),
        "mid" => (0.755, 0.10),
        "body" => (0.84, 0.072),
        "lip" => (0.925, 0.036),
        "pale" => (0.965, 0.014),
        "band" if yellow => (0.82, 0.135),
        "edge" if yellow => (0.89, 0.10),
        "on" if yellow => (0.36, 0.07),
        "band" => (0.585, 0.128),
        "edge" => (0.68, 0.115),
        _ => (1., 0.),
    };
    let rgb = theme::oklch(lightness, chroma * strength, hue);
    let byte = |v: f32| (v * 255.).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(rgb.r), byte(rgb.g), byte(rgb.b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_place_template_is_filled_in_both_sizes() {
        for &art in ALL {
            for (small, grid) in [(true, "0 0 16 16"), (false, "0 0 48 48")] {
                for tone_override in [PlaceTone::Default, PlaceTone::Amber, PlaceTone::Red] {
                    let rendered = svg(art, tone_override, small);
                    assert!(rendered.contains(grid), "{art:?} small={small}");
                    assert!(rendered.trim_end().ends_with("</svg>"), "{art:?}");
                    assert!(
                        !rendered.contains(['{', '}']),
                        "{art:?} has unresolved placeholder: {rendered}"
                    );
                }
            }
        }
    }

    #[test]
    fn ink_stands_out_clearly_against_body_for_every_place() {
        let luminance = |css: &str| {
            let value = u32::from_str_radix(&css[1..], 16).unwrap();
            let channel = |shift: u32| {
                let v = f32::from(((value >> shift) & 0xff) as u8) / 255.;
                if v <= 0.040_45 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        };
        for &art in ALL {
            let (hue, strength) = default_hue(art);
            let body = luminance(&tone(hue, strength, "body"));
            let ink = luminance(&tone(hue, strength, "ink"));
            let contrast = (body.max(ink) + 0.05) / (body.min(ink) + 0.05);
            assert!(
                contrast >= 3.0,
                "{art:?} body/ink contrast too low: {contrast}"
            );
        }
    }
}
