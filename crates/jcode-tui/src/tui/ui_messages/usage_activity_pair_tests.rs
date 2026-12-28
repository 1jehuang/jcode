use super::*;

#[test]
fn narrow_local_spend_preserves_all_windows_and_quota_bar() {
    let spend = "cost unknown (1 unpriced) today · <$0.01 + unknown cost (2 unpriced) this month · $12.34 + unknown cost (3 unpriced) all-time (est.)";
    let content = format!("*%\t42\n= Credits\t42%\t\n: Local spend (this machine)\t{spend}");
    let card = ProviderCard::parse(&content).unwrap();
    let expected: String = spend.split_whitespace().collect();
    for width in [12, 22, 24, 40, 54, 70] {
        let lines = card.render("OpenRouter", width);
        assert!(lines.iter().all(|line| line.width() <= width));
        let text: String = lines
            .iter()
            .map(ToString::to_string)
            .collect::<String>()
            .chars()
            .filter(|ch| !ch.is_whitespace() && *ch != '│')
            .collect();
        assert!(text.contains(&expected), "{width}: {text}");
        assert!(text.contains('▰'), "{width}: {text}");
    }
}

#[test]
fn narrow_activity_keeps_estimates_markers_and_missing_distinct() {
    for width in 1..=58 {
        for (today, expected) in [
            ("No recorded usage", "Norecordedusage"),
            ("Usage unavailable (unreadable ledger)", "unreadableledger"),
            ("50 in · 5 out · <$0.01 est.", "<$0.01"),
            ("50 in · 5 out · cost unknown (2 unpriced)", "Unknown*"),
        ] {
            let lines = activity_summary_lines(
                today,
                "100 in · 10 out · 40 cache creation · $12345678.90 est. + unknown cost (3 unpriced) · partial tokens",
                width,
            );
            assert!(lines.iter().all(|line| line.width() <= width));
            let text: String = lines
                .iter()
                .map(ToString::to_string)
                .collect::<String>()
                .split_whitespace()
                .collect();
            for visible in [
                expected,
                "Est.APIvalue",
                "$12,345,678.90*",
                "Cachecreation",
                "unknowncost(3unpriced)",
                "partialtokens",
                "notabill",
            ] {
                assert!(
                    text.contains(visible),
                    "missing {visible} at {width}: {text}"
                );
            }
            assert!(!text.contains("$0.00"), "{width}: {text}");
        }
    }
}

#[test]
fn incomplete_activity_pairs_keep_original_details_and_tracking() {
    for period in ["Today", "Lifetime"] {
        let content =
            format!("*ok\tReady\n: {period}\tNo recorded usage\n: Tracking\tcustom caveat");
        let card = ProviderCard::parse(&content).expect("valid card");
        let lines = card.body_lines(58, false);
        let text = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains(period), "{text}");
        assert!(text.contains("No recorded usage"), "{text}");
        assert!(text.contains("Tracking"), "{text}");
        assert!(text.contains("custom caveat"), "{text}");
        assert!(!text.contains("Jcode usage"), "{text}");
        for width in [1, 12, 24, 64] {
            assert!(
                card.render("OpenAI", width)
                    .iter()
                    .all(|line| line.width() <= width)
            );
        }
    }
}

#[test]
fn complete_activity_pair_renders_summary_once_in_any_row_order() {
    for rows in [
        ": Today\tNo recorded usage\n: Lifetime\t100 in · 20 out · cost unknown\n: Tracking\told caveat",
        ": Tracking\told caveat\n: Lifetime\t100 in · 20 out · cost unknown\n: Today\tNo recorded usage",
    ] {
        let content = format!("*ok\tReady\n{rows}");
        let card = ProviderCard::parse(&content).expect("valid card");
        let text = card
            .body_lines(58, false)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(text.matches("Jcode usage").count(), 1, "{text}");
        assert!(text.contains("Today"), "{text}");
        assert!(text.contains("Lifetime"), "{text}");
        assert!(!text.contains("old caveat"), "{text}");
    }
}
