use super::*;

#[test]
fn menubar_warm_start_check_is_separate_from_reporting_modes() {
    on_cli_parser_stack(|| {
        let args = [
            "jcode",
            "--no-selfdev",
            "--no-update",
            "menubar",
            "--ensure",
        ];
        let parsed = Args::try_parse_from(args).unwrap();
        assert_ne!(
            crate::cli::proctitle::initial_title(&parsed),
            "jcode menubar"
        );
        assert!(matches!(
            parsed.command,
            Some(Command::Menubar {
                ensure: true,
                once: false,
                json: false
            })
        ));
        for mode in ["--once", "--json"] {
            assert!(Args::try_parse_from(args.into_iter().chain([mode])).is_err());
        }
    });
}
