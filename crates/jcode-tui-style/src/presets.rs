//! Named style presets.
//!
//! Customizing 22 individual color roles is a lot of work before the TUI looks
//! like *your* terminal, so the style layer ships a small set of curated whole
//! looks. A preset is a complete role override: applying one writes every role,
//! exactly the same map `/colors generate <seed>` produces, so the existing
//! frame-time substitution, light-mode adaptation, and harmony scoring all keep
//! working unchanged.
//!
//! Presets compose with the rest of `[display]`: `colors` still overrides
//! individual roles on top of a preset, `theme` still controls light/dark, and
//! the other new presentation knobs (box border style, prompt glyph, header
//! rows) are independent choices. Selecting a preset therefore records a name in
//! `display.style_preset` and also materializes its colors into
//! `display.colors`, because a preset is what the user chose the palette to be
//! and the config file should say so without anyone having to run `/colors
//! export`.

use crate::palette::{Palette, Role};

/// A whole-palette style preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StylePreset {
    /// jcode's historical palette: the tried-and-true default (default).
    #[default]
    Default,
    /// Warm, low-glare amber/green look. Reads like a terminal from the 90s.
    Warm,
    /// High-contrast cool blues and cyans for bright rooms and OLED panels.
    Cool,
    /// Emerald and teal accents, tuned for greenery/teal-heavy terminals.
    Forest,
    /// Purple/violet accents, less saturated than the default's `accent` role.
    Violet,
    /// Pink and rose accents, deliberately bold.
    Rose,
    /// Near-neutral grays with one saturated accent. Minimal.
    Mono,
    /// Warm sand and terracotta on dark. High readability, low glare.
    Terracotta,
    /// A black-and-white terminal look: everything is a shade of gray.
    Nocturne,
    /// The Centre Rail world: olive ground, sage identity, terracotta alerts.
    Olive,
}

impl StylePreset {
    /// Stable config key.
    pub const fn key(self) -> &'static str {
        match self {
            StylePreset::Default => "default",
            StylePreset::Warm => "warm",
            StylePreset::Cool => "cool",
            StylePreset::Forest => "forest",
            StylePreset::Violet => "violet",
            StylePreset::Rose => "rose",
            StylePreset::Mono => "mono",
            StylePreset::Terracotta => "terracotta",
            StylePreset::Nocturne => "nocturne",
            StylePreset::Olive => "olive",
        }
    }

    /// Look up a preset by config key (case/separator insensitive).
    pub fn from_key(key: &str) -> Option<Self> {
        let normalized = key.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        ALL_PRESETS.iter().copied().find(|p| p.key() == normalized)
    }

    /// One-line human description used by the picker UI and `/colors preset`.
    pub fn description(self) -> &'static str {
        match self {
            StylePreset::Default => "jcode's original, carefully balanced palette",
            StylePreset::Warm => "warm amber and green, low glare like an old terminal",
            StylePreset::Cool => "cool blues and cyans with strong contrast",
            StylePreset::Forest => "green and teal accents for a calm terminal",
            StylePreset::Violet => "purple accents, softer than the default accent",
            StylePreset::Rose => "bold pink and rose accents",
            StylePreset::Mono => "near-neutral grays with a single saturated accent",
            StylePreset::Terracotta => "warm sand and terracotta on a dark background",
            StylePreset::Nocturne => "fully grayscale: every role is a shade of gray",
            StylePreset::Olive => "olive and sage on a dark olive ground; the Centre Rail world",
        }
    }

    /// The complete role palette this preset produces.
    ///
    /// The default preset returns the built-in defaults with nothing
    /// overridden, so selecting it is exactly the same as clearing
    /// `[display.colors]`.
    pub fn palette(self) -> Palette {
        let mut palette = Palette::default();
        for (role, rgb) in self.overrides() {
            palette.set(*role, *rgb);
        }
        palette
    }

    /// Every role this preset changes, as `(role, rgb)` pairs.
    ///
    /// `Default` returns an empty slice (it is the built-in palette). Other
    /// presets override all roles so `/colors export` shows the complete
    /// materialized palette.
    pub fn overrides(self) -> &'static [(Role, (u8, u8, u8))] {
        match self {
            StylePreset::Default => &[],
            StylePreset::Warm => &[
                (Role::User, (221, 135, 174)),
                (Role::Ai, (74, 189, 156)),
                (Role::Tool, (178, 162, 157)),
                (Role::FileLink, (194, 158, 128)),
                (Role::Dim, (109, 109, 109)),
                (Role::Accent, (221, 135, 175)),
                (Role::System, (108, 171, 236)),
                (Role::Queued, (167, 175, 48)),
                (Role::Asap, (243, 163, 114)),
                (Role::Pending, (109, 109, 109)),
                (Role::UserText, (227, 222, 222)),
                (Role::UserBg, (42, 36, 30)),
                (Role::AiText, (217, 208, 207)),
                (Role::HeaderIcon, (229, 136, 131)),
                (Role::HeaderName, (175, 175, 175)),
                (Role::HeaderSession, (243, 243, 243)),
                (Role::Success, (103, 188, 123)),
                (Role::Warning, (197, 163, 44)),
                (Role::Error, (243, 125, 131)),
                (Role::Info, (126, 166, 238)),
                (Role::Border, (109, 109, 109)),
                (Role::SelectionBg, (36, 30, 24)),
            ],
            StylePreset::Cool => &[
                (Role::User, (42, 178, 203)),
                (Role::Ai, (131, 175, 99)),
                (Role::Tool, (146, 164, 165)),
                (Role::FileLink, (120, 168, 189)),
                (Role::Dim, (103, 103, 103)),
                (Role::Accent, (143, 152, 231)),
                (Role::System, (31, 181, 183)),
                (Role::Queued, (151, 158, 67)),
                (Role::Asap, (243, 149, 139)),
                (Role::Pending, (103, 103, 103)),
                (Role::UserText, (213, 218, 218)),
                (Role::UserBg, (24, 33, 44)),
                (Role::AiText, (197, 206, 207)),
                (Role::HeaderIcon, (30, 180, 190)),
                (Role::HeaderName, (169, 169, 169)),
                (Role::HeaderSession, (236, 236, 236)),
                (Role::Success, (97, 181, 117)),
                (Role::Warning, (190, 156, 34)),
                (Role::Error, (236, 118, 125)),
                (Role::Info, (104, 164, 229)),
                (Role::Border, (103, 103, 103)),
                (Role::SelectionBg, (18, 27, 38)),
            ],
            StylePreset::Forest => &[
                (Role::User, (119, 180, 112)),
                (Role::Ai, (45, 180, 205)),
                (Role::Tool, (164, 162, 148)),
                (Role::FileLink, (182, 158, 119)),
                (Role::Dim, (105, 105, 105)),
                (Role::Accent, (35, 182, 195)),
                (Role::System, (147, 176, 32)),
                (Role::Queued, (192, 157, 67)),
                (Role::Asap, (238, 159, 110)),
                (Role::Pending, (105, 105, 105)),
                (Role::UserText, (218, 220, 216)),
                (Role::UserBg, (28, 36, 31)),
                (Role::AiText, (203, 207, 201)),
                (Role::HeaderIcon, (135, 177, 99)),
                (Role::HeaderName, (171, 171, 171)),
                (Role::HeaderSession, (238, 238, 238)),
                (Role::Success, (99, 183, 119)),
                (Role::Warning, (192, 158, 37)),
                (Role::Error, (238, 120, 127)),
                (Role::Info, (10, 181, 206)),
                (Role::Border, (105, 105, 105)),
                (Role::SelectionBg, (22, 30, 25)),
            ],
            StylePreset::Violet => &[
                (Role::User, (151, 149, 229)),
                (Role::Ai, (48, 183, 165)),
                (Role::Tool, (157, 159, 172)),
                (Role::FileLink, (159, 157, 178)),
                (Role::Dim, (103, 103, 103)),
                (Role::Accent, (175, 141, 218)),
                (Role::System, (111, 162, 230)),
                (Role::Queued, (190, 155, 65)),
                (Role::Asap, (236, 157, 108)),
                (Role::Pending, (103, 103, 103)),
                (Role::UserText, (215, 217, 220)),
                (Role::UserBg, (33, 30, 43)),
                (Role::AiText, (201, 204, 211)),
                (Role::HeaderIcon, (132, 156, 232)),
                (Role::HeaderName, (169, 169, 169)),
                (Role::HeaderSession, (236, 236, 236)),
                (Role::Success, (97, 181, 117)),
                (Role::Warning, (190, 156, 34)),
                (Role::Error, (236, 119, 125)),
                (Role::Info, (30, 181, 188)),
                (Role::Border, (103, 103, 103)),
                (Role::SelectionBg, (27, 24, 37)),
            ],
            StylePreset::Rose => &[
                (Role::User, (214, 135, 185)),
                (Role::Ai, (75, 177, 223)),
                (Role::Tool, (169, 161, 174)),
                (Role::FileLink, (193, 150, 172)),
                (Role::Dim, (108, 108, 108)),
                (Role::Accent, (207, 137, 197)),
                (Role::System, (131, 162, 237)),
                (Role::Queued, (138, 181, 73)),
                (Role::Asap, (242, 162, 113)),
                (Role::Pending, (108, 108, 108)),
                (Role::UserText, (224, 221, 223)),
                (Role::UserBg, (44, 32, 37)),
                (Role::AiText, (214, 206, 211)),
                (Role::HeaderIcon, (214, 135, 185)),
                (Role::HeaderName, (174, 174, 174)),
                (Role::HeaderSession, (242, 242, 242)),
                (Role::Success, (102, 186, 122)),
                (Role::Warning, (195, 161, 41)),
                (Role::Error, (241, 123, 130)),
                (Role::Info, (109, 169, 235)),
                (Role::Border, (108, 108, 108)),
                (Role::SelectionBg, (38, 26, 31)),
            ],
            StylePreset::Terracotta => &[
                (Role::User, (227, 135, 126)),
                (Role::Ai, (40, 186, 187)),
                (Role::Tool, (176, 160, 156)),
                (Role::FileLink, (194, 155, 128)),
                (Role::Dim, (107, 107, 107)),
                (Role::Accent, (247, 117, 129)),
                (Role::System, (189, 142, 215)),
                (Role::Queued, (165, 173, 45)),
                (Role::Asap, (244, 158, 121)),
                (Role::Pending, (107, 107, 107)),
                (Role::UserText, (224, 220, 219)),
                (Role::UserBg, (40, 34, 32)),
                (Role::AiText, (214, 206, 203)),
                (Role::HeaderIcon, (224, 139, 105)),
                (Role::HeaderName, (173, 173, 173)),
                (Role::HeaderSession, (241, 241, 241)),
                (Role::Success, (101, 186, 121)),
                (Role::Warning, (194, 160, 41)),
                (Role::Error, (241, 123, 129)),
                (Role::Info, (78, 176, 224)),
                (Role::Border, (107, 107, 107)),
                (Role::SelectionBg, (34, 28, 26)),
            ],
            StylePreset::Mono => &[
                (Role::User, (112, 139, 140)),
                (Role::Ai, (169, 158, 178)),
                (Role::Tool, (192, 196, 191)),
                (Role::FileLink, (220, 228, 237)),
                (Role::Dim, (101, 101, 101)),
                (Role::Accent, (210, 191, 176)),
                (Role::System, (209, 234, 224)),
                (Role::Queued, (193, 159, 69)),
                (Role::Asap, (232, 174, 136)),
                (Role::Pending, (101, 101, 101)),
                (Role::UserText, (217, 213, 212)),
                (Role::UserBg, (30, 30, 32)),
                (Role::AiText, (204, 200, 200)),
                (Role::HeaderIcon, (181, 157, 152)),
                (Role::HeaderName, (166, 166, 166)),
                (Role::HeaderSession, (234, 234, 234)),
                (Role::Success, (94, 179, 115)),
                (Role::Warning, (187, 153, 29)),
                (Role::Error, (233, 116, 123)),
                (Role::Info, (129, 131, 151)),
                (Role::Border, (101, 101, 101)),
                (Role::SelectionBg, (24, 24, 26)),
            ],
            StylePreset::Nocturne => &[
                (Role::User, (108, 130, 131)),
                (Role::Ai, (165, 150, 163)),
                (Role::Tool, (183, 187, 192)),
                (Role::FileLink, (228, 215, 213)),
                (Role::Dim, (93, 93, 93)),
                (Role::Accent, (190, 187, 169)),
                (Role::System, (203, 222, 232)),
                (Role::Queued, (172, 138, 46)),
                (Role::Asap, (210, 154, 116)),
                (Role::Pending, (93, 93, 93)),
                (Role::UserText, (205, 206, 203)),
                (Role::UserBg, (24, 24, 26)),
                (Role::AiText, (192, 193, 191)),
                (Role::HeaderIcon, (150, 159, 143)),
                (Role::HeaderName, (158, 158, 158)),
                (Role::HeaderSession, (225, 225, 225)),
                (Role::Success, (86, 170, 107)),
                (Role::Warning, (179, 145, 10)),
                (Role::Error, (224, 108, 115)),
                (Role::Info, (139, 119, 124)),
                (Role::Border, (93, 93, 93)),
                (Role::SelectionBg, (18, 18, 20)),
            ],
            StylePreset::Olive => &[
                (Role::User, (127, 178, 232)),
                (Role::Ai, (168, 214, 154)),
                (Role::Tool, (168, 169, 154)),
                (Role::FileLink, (127, 178, 232)),
                (Role::Dim, (138, 145, 127)),
                (Role::Accent, (154, 138, 208)),
                (Role::System, (224, 138, 90)),
                (Role::Queued, (111, 117, 102)),
                (Role::Asap, (201, 160, 46)),
                (Role::Pending, (111, 117, 102)),
                (Role::UserText, (223, 224, 213)),
                (Role::UserBg, (15, 18, 16)),
                (Role::AiText, (200, 203, 189)),
                (Role::HeaderIcon, (168, 214, 154)),
                (Role::HeaderName, (223, 224, 213)),
                (Role::HeaderSession, (138, 145, 127)),
                (Role::Success, (168, 214, 154)),
                (Role::Warning, (201, 160, 46)),
                (Role::Error, (194, 80, 60)),
                (Role::Info, (127, 178, 232)),
                (Role::Border, (58, 66, 50)),
                (Role::SelectionBg, (28, 34, 26)),
            ],
        }
    }

    /// Which preset a materialized color map corresponds to, if any.
    ///
    /// A user's own hand-tuning is never mistaken for a preset: the map must
    /// contain every role the preset overrides. `StylePreset::Default` declares
    /// no overrides (it *is* the built-in palette), so an empty or hand-tuned
    /// map is "custom", never "default". `/colors export` of the default
    /// palette produces an empty map for exactly this reason.
    pub fn detect(self, colors: &std::collections::BTreeMap<String, String>) -> Option<Self> {
        let overrides = self.overrides();
        if overrides.is_empty() {
            return None;
        }
        overrides
            .iter()
            .all(|(role, rgb)| {
                colors
                    .get(role.key())
                    .and_then(|hex| crate::palette::parse_hex(hex))
                    .map(|candidate| candidate == *rgb)
                    .unwrap_or(false)
            })
            .then_some(self)
    }

    /// Name the palette a config's `colors` map currently materializes.
    ///
    /// Returns `None` for a custom map, which is the honest answer: the user
    /// changed something themselves.
    pub fn detect_from_any(colors: &std::collections::BTreeMap<String, String>) -> Option<Self> {
        ALL_PRESETS.iter().copied().find(|preset| preset.detect(colors).is_some())
    }
}

/// Every preset, in picker order.
pub const ALL_PRESETS: &[StylePreset] = &[
    StylePreset::Default,
    StylePreset::Warm,
    StylePreset::Cool,
    StylePreset::Forest,
    StylePreset::Violet,
    StylePreset::Rose,
    StylePreset::Mono,
    StylePreset::Terracotta,
    StylePreset::Nocturne,
    StylePreset::Olive,
];

#[cfg(test)]
mod tests {
    use super::*;

    use crate::palette::to_hex;

    #[test]
    fn every_preset_has_a_unique_key_and_roundtrips() {
        let mut keys = std::collections::HashSet::new();
        for preset in ALL_PRESETS.iter().copied() {
            assert!(keys.insert(preset.key()), "duplicate key {}", preset.key());
            assert_eq!(StylePreset::from_key(preset.key()), Some(preset));
            assert_eq!(StylePreset::from_key(&preset.key().to_uppercase()), Some(preset));
            assert_eq!(StylePreset::from_key("definitely-not-a-preset"), None);
        }
    }

    /// A preset must be a *whole* palette: leaving a role unmoved would mix two
    /// looks and make `/colors harmony` scores meaningless.
    #[test]
    fn every_preset_except_default_overrides_all_roles() {
        for preset in ALL_PRESETS.iter().copied() {
            let overrides = preset.overrides();
            if preset == StylePreset::Default {
                assert!(overrides.is_empty(), "default is the built-in palette");
                continue;
            }
            assert_eq!(
                overrides.len(),
                crate::palette::ALL_ROLES.len(),
                "{} must set every role",
                preset.key()
            );
            for role in crate::palette::ALL_ROLES.iter().copied() {
                assert!(
                    overrides.iter().any(|(r, _)| *r == role),
                    "{} leaves {} at the default",
                    preset.key(),
                    role.key()
                );
            }
        }
    }

    /// Applying a preset yields exactly the colors it declares, and its
    /// palette round-trips through detection so the config can name it again.
    #[test]
    fn applying_a_preset_and_detecting_it_round_trips() {
        use crate::palette::to_hex;
        for preset in ALL_PRESETS.iter().copied() {
            let palette = preset.palette();
            if matches!(preset, StylePreset::Default) {
                assert!(!palette.has_overrides());
                // The default is what an unconfigured palette already is, and
                // an unconfigured map reports "custom" rather than "default".
                assert_eq!(StylePreset::Default.detect(&std::collections::BTreeMap::new()), None);
                assert_eq!(StylePreset::detect_from_any(&std::collections::BTreeMap::new()), None);
                continue;
            }
            assert!(palette.has_overrides());
            let mut colors = std::collections::BTreeMap::new();
            for (role, rgb) in preset.overrides() {
                colors.insert(role.key().to_string(), to_hex(*rgb));
            }
            assert_eq!(preset.detect(&colors), Some(preset));
            assert_eq!(StylePreset::detect_from_any(&colors), Some(preset));
            // A preset is never confused with a different preset.
            for other in ALL_PRESETS.iter().copied() {
                if other != preset {
                    assert_eq!(
                        other.detect(&colors),
                        None,
                        "{} matched {}'s palette",
                        preset.key(),
                        other.key()
                    );
                }
            }
        }
    }

    /// A color map that a user edited after applying a preset is *their*
    /// palette, and `/colors` says "custom", not the preset's name.
    #[test]
    fn a_hand_tuned_map_is_not_detected_as_a_preset() {
        // Default has no overrides, so `all()` on an empty iterator trivially
        // succeeds: detect() must special-case the empty preset.
        let mut colors = std::collections::BTreeMap::new();
        for (role, rgb) in StylePreset::Cool.overrides() {
            colors.insert(role.key().to_string(), to_hex(*rgb));
        }
        colors.insert(Role::User.key().to_string(), to_hex((1, 2, 3)));
        assert_eq!(StylePreset::Cool.detect(&colors), None);
        assert_eq!(StylePreset::detect_from_any(&colors), None);
        assert_eq!(StylePreset::detect_from_any(&std::collections::BTreeMap::new()), None);
    }

    #[test]
    fn partial_presets_are_not_detected() {
        use crate::palette::to_hex;
        let mut colors = std::collections::BTreeMap::new();
        colors.insert(Role::User.key().to_string(), to_hex((230, 175, 95)));
        assert_eq!(StylePreset::Warm.detect(&colors), None);
        assert_eq!(StylePreset::detect_from_any(&colors), None);
    }

    /// Presets exist to look good: every one must score at least a passing
    /// harmony on its own background, so the picker never offers a broken look.
    #[test]
    fn every_preset_scores_acceptably_on_its_own_background() {
        for preset in ALL_PRESETS.iter().copied() {
            let palette = preset.palette();
            if !palette.has_overrides() {
                continue;
            }
            let background = palette.rgb(Role::UserBg);
            if std::env::var("DIAG").is_ok() {
                let report = crate::harmony::analyze(&palette, background);
                println!("== {}", preset.key());
                for criterion in &report.criteria {
                    println!("  {}\t{}w\t{}\t{:?}", criterion.name, criterion.weight, criterion.score, criterion.findings);
                }
            }
            let report = crate::harmony::analyze(&palette, background);
            assert!(
                report.score >= 55,
                "{} scored only {}/100 ({})",
                preset.key(),
                report.score,
                report.grade()
            );
        }
    }
}
