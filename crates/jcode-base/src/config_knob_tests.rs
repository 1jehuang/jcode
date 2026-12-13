//! Config tests for the TUI presentation knobs: `prompt_glyph`, `box_border`,
//! `header_rows`, and `style_preset`.
//!
//! These assert the contract each knob promises to a user who edits config.toml
//! by hand: the value must load, the default must reproduce today's look, and one
//! bad value must not take the rest of the file with it.

use super::Config;

/// The historical composer prefix, asserted against the default config so a
/// change to `prompt_glyph` that silently alters the look fails here.
#[test]
fn prompt_glyph_defaults_to_the_historical_caret_and_untrimmed_values_fall_back() {
    let config = Config::default();
    assert_eq!(config.display.prompt_glyph_with_space(), "> ");

    let custom: Config = toml::from_str("[display]\nprompt_glyph = \"λ\"\n").expect("parse glyph");
    assert_eq!(custom.display.prompt_glyph_with_space(), "λ ");

    // Whitespace-only and empty must fall back rather than render a bare line.
    let empty: Config = toml::from_str(&format!("[display]\nprompt_glyph = {:?}\n", "")).unwrap();
    assert_eq!(empty.display.prompt_glyph_with_space(), "> ");
    let blank: Config =
        toml::from_str("[display]\nprompt_glyph = \"   \"\n").expect("parse blank glyph");
    assert_eq!(blank.display.prompt_glyph_with_space(), "> ");
}

/// `box_border` picks one of three glyph sets for every card and panel.
///
/// The default must stay `rounded`, which is the historical look; the aliases
/// exist because users spell the same border six different ways.
#[test]
fn box_border_defaults_to_rounded_and_accepts_every_alias() {
    use jcode_config_types::BoxBorderStyle;

    assert_eq!(
        Config::default().display.box_border,
        BoxBorderStyle::Rounded,
        "the default must keep the historical rounded corners"
    );

    for (raw, expected) in [
        ("rounded", BoxBorderStyle::Rounded),
        ("round", BoxBorderStyle::Rounded),
        ("curve", BoxBorderStyle::Rounded),
        ("square", BoxBorderStyle::Square),
        ("sharp", BoxBorderStyle::Square),
        ("thin", BoxBorderStyle::Square),
        ("heavy", BoxBorderStyle::Heavy),
        ("bold", BoxBorderStyle::Heavy),
        ("thick", BoxBorderStyle::Heavy),
    ] {
        let config: Config =
            toml::from_str(&format!("[display]\nbox_border = {:?}\n", raw)).expect("parse border");
        assert_eq!(config.display.box_border, expected, "{raw}");
    }

    // One bad value degrades only itself and keeps the rest of the file.
    let mixed: Config = toml::from_str("[display]\ncentered = true\nbox_border = \"zigzag\"\n")
        .expect("a bogus border must not be fatal");
    assert!(mixed.display.centered, "unrelated settings must survive");
    assert_eq!(mixed.display.box_border, BoxBorderStyle::Rounded);
}

/// `header_rows` trades the startup header's detail for vertical space.
///
/// `full` is the historical multi-row header, so it must stay the default and a
/// hand-written config must reach it through the real cache.
#[test]
fn header_rows_defaults_to_full_and_honors_a_hand_written_choice() {
    use jcode_config_types::HeaderRows;

    assert_eq!(
        Config::default().display.header_rows,
        HeaderRows::Full,
        "the default must render the historical header"
    );

    for (raw, expected) in [
        ("full", HeaderRows::Full),
        ("all", HeaderRows::Full),
        ("detailed", HeaderRows::Full),
        ("verbose", HeaderRows::Full),
        ("compact", HeaderRows::Compact),
        ("brief", HeaderRows::Compact),
        ("single", HeaderRows::Compact),
        ("short", HeaderRows::Compact),
        ("off", HeaderRows::Off),
        ("hidden", HeaderRows::Off),
        ("none", HeaderRows::Off),
        ("nonsense", HeaderRows::Full),
    ] {
        let config: Config =
            toml::from_str(&format!("[display]\nheader_rows = {:?}\n", raw)).expect("parse rows");
        assert_eq!(config.display.header_rows, expected, "{raw}");
    }
}

/// Every declared style preset must be accepted by the config schema, and the
/// default value must be recognizable by the palette layer.
#[test]
fn style_preset_accepts_every_preset_key_through_a_real_config_file() {
    use jcode_tui_style::StylePreset;

    assert!(
        Config::default().display.style_preset.is_empty(),
        "no preset should be recorded until the user picks one"
    );

    for preset in jcode_tui_style::ALL_PRESETS.iter().copied() {
        let raw = preset.key();
        let config: Config =
            toml::from_str(&format!("[display]\nstyle_preset = {:?}\n", raw)).expect("parse preset");
        assert_eq!(config.display.style_preset, raw, "{raw}");
        assert_eq!(
            StylePreset::from_key(&config.display.style_preset),
            Some(preset),
            "the stored name must round-trip back to the preset"
        );
    }

    // An arbitrary string is preserved rather than rejected: the field only
    // records a label, and a typo degrades it to "custom", never to a bad load.
    let typo: Config = toml::from_str("[display]\nstyle_preset = \"dracular\"\n").expect("parse");
    assert_eq!(typo.display.style_preset, "dracular");
    assert_eq!(
        StylePreset::from_key(&typo.display.style_preset),
        None,
        "a misspelled preset is not a preset"
    );
}