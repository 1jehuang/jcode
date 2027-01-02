#[test]
fn login_no_browser_flag_parses() {
    std::thread::Builder::new()
        .name("parse-copilot-cli".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let args = Args::try_parse_from(["jcode", "login", "--no-browser"]).unwrap();
            match args.command {
                Some(Command::Login {
                    provider,
                    copilot_enterprise_url,
                    account,
                    no_browser,
                    print_auth_url,
                    callback_url,
                    auth_code,
                    json,
                    complete,
                    google,
                    api_base,
                    api_key,
                    api_key_env,
                    no_validate,
                    flow_id,
                    cancel,
                    device_code,
                    region,
                }) => {
                    assert!(region.is_none());
                    assert!(provider.is_none());
                    assert!(copilot_enterprise_url.is_none());
                    assert!(account.is_none());
                    assert!(no_browser);
                    assert!(!device_code);
                    assert!(!print_auth_url);
                    assert!(callback_url.is_none());
                    assert!(auth_code.is_none());
                    assert!(!json);
                    assert!(!complete);
                    assert!(google.google_access_tier.is_none());
                    assert!(google.google_services.is_none());
                    assert!(!google.setup);
                    assert!(google.google_client_json.is_none());
                    assert!(api_base.is_none());
                    assert!(api_key.is_none());
                    assert!(api_key_env.is_none());
                    assert!(!no_validate);
                    assert!(flow_id.is_none());
                    assert!(!cancel);
                }
                other => panic!("unexpected command: {:?}", other),
            }

            let args = Args::try_parse_from(["jcode", "login", "--headless"]).unwrap();
            match args.command {
                Some(Command::Login { no_browser, .. }) => assert!(no_browser),
                other => panic!("unexpected command: {:?}", other),
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn copilot_enterprise_host_flags_parse_without_accepting_other_cancel_inputs() {
    std::thread::Builder::new().name("parse-copilot-cli".into()).stack_size(16 * 1024 * 1024)
        .spawn(|| {
    for flag in ["--enterprise-url", "--github-host"] {
        let args =
            Args::try_parse_from(["jcode", "login", "copilot", flag, "tenant.ghe.com"]).unwrap();
        assert!(
            matches!(args.command, Some(Command::Login { copilot_enterprise_url: Some(host), .. }) if host == "tenant.ghe.com")
        );
        assert!(
            Args::try_parse_from([
                "jcode",
                "login",
                "copilot",
                "--cancel",
                "--flow-id",
                "one",
                flag,
                "tenant.ghe.com"
            ])
            .is_err()
        );
    }

        }).unwrap().join().unwrap();
}
