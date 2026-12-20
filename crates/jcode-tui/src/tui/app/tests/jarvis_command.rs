use super::{App, KeyCode, KeyModifiers, TuiState, create_test_app, remote};
use crate::protocol::{Request, ServerEvent};
use crate::tui::{backend::RemoteConnection, jarvis};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};

struct Client {
    app: App,
    remote: RemoteConnection,
    peer: BufReader<crate::transport::Stream>,
}

// Jarvis flags and the config cache are process-wide. Give each test its own
// process and an exclusive PATH that cannot select a real audio backend.
fn isolated(player_available: bool, check: impl AsyncFnOnce(&mut Client)) {
    const CHILD: &str = "JCODE_TEST_JARVIS_COMMAND_CHILD";
    if jcode_env::var_os(CHILD).is_none() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        if player_available {
            let player = bin.join("espeak-ng");
            std::fs::write(
                &player,
                "#!/bin/sh\n[ \"$1\" = --version ] && exit 0\n: > \"$HOME/playback\"\nexit 1\n",
            )
            .unwrap();
            std::fs::set_permissions(player, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let output = jcode_env::command(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env_clear()
            .env(CHILD, "1")
            .env("HOME", home.path())
            .env("JCODE_HOME", home.path().join(".jcode"))
            .env("PATH", bin)
            .current_dir(home.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("JARVIS_CHECKED"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!home.path().join("playback").exists());
        return;
    }

    let mut app = create_test_app();
    app.is_remote = true;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut remote = RemoteConnection::dummy();
            let peer = BufReader::new(remote.take_dummy_peer().unwrap());
            let mut client = Client { app, remote, peer };
            client.session("first");
            client.remote.mark_history_loaded();
            check(&mut client).await;
        });
    println!("JARVIS_CHECKED");
}

impl Client {
    fn session(&mut self, id: &str) {
        self.app.handle_server_event(
            ServerEvent::SessionId {
                session_id: id.into(),
            },
            &mut self.remote,
        );
    }

    async fn enter(&mut self, command: &str, expected: &str) {
        let busy = self.app.is_processing;
        self.app.input = command.into();
        self.app.cursor_pos = command.len();
        self.app
            .handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut self.remote)
            .await
            .unwrap();
        assert!(self.app.input.is_empty());
        assert_eq!(self.app.is_processing, busy);
        assert!(!self.app.pending_turn && self.app.queued_messages.is_empty());
        let reply = &self.app.display_messages().last().unwrap().content;
        assert!(reply.contains(expected), "{command}: {reply}");
    }

    async fn registration(&mut self, enabled: bool) -> u64 {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(2), self.peer.read_line(&mut line))
            .await
            .expect("missing ConfigureTools request")
            .unwrap();
        let Request::ConfigureTools { id, tools } = serde_json::from_str(&line).unwrap() else {
            panic!("expected ConfigureTools, got {line}");
        };
        assert_eq!(self.remote.local_tools_request, Some((id, enabled)));
        if enabled {
            assert_eq!(tools.custom.len(), 1);
            assert_eq!(tools.custom[0].name, "speak");
            assert!(tools.system_prompt_append.unwrap().contains("Jarvis"));
        } else {
            assert!(tools.custom.is_empty());
            assert!(tools.system_prompt_append.is_none());
        }
        id
    }

    fn ack(&mut self, id: u64) {
        self.app
            .handle_server_event(ServerEvent::Ack { id }, &mut self.remote);
        assert!(self.remote.local_tools_request.is_none());
    }

    async fn follow_up(&mut self) {
        remote::process_remote_followups(&mut self.app, &mut self.remote).await;
    }

    async fn control(&mut self, command: &str) -> String {
        remote::handle_debug_command(&mut self.app, command, &mut self.remote).await
    }
}

#[test]
fn targeted_jarvis_control_preserves_the_composer_and_requires_the_idle_owner() {
    isolated(true, async |client| {
        client.app.input = "unfinished draft".into();
        client.app.cursor_pos = 2;
        client.app.pending_images = vec![("image/png".into(), "draft-image".into())];
        let next = client.remote.next_request_id_for_test();
        for wrong in ["jarvis:on:", "jarvis:on:second"] {
            assert!(client.control(wrong).await.starts_with("ERR:"));
        }
        client.app.is_processing = true;
        assert!(client.control("jarvis:on:first").await.starts_with("ERR:"));
        client.app.is_processing = false;
        assert!(!jarvis::enabled());
        assert_eq!(client.remote.next_request_id_for_test(), next);

        assert!(client.control("jarvis:on:first").await.starts_with("OK:"));
        let id = client.registration(true).await;
        assert!(!client.remote.jarvis_tools_configured);
        assert!(client.control("jarvis:on:first").await.starts_with("ERR:"));
        client.ack(id);
        let state: serde_json::Value =
            serde_json::from_str(&client.control("state").await).unwrap();
        assert_eq!(state["jarvis_ready"], true);
        assert_eq!(state["jarvis_always_on"], false);
        assert_eq!(state["jarvis_screen"], false);
        assert!(jarvis::session_only());
        assert_eq!(client.app.input, "unfinished draft");
        assert_eq!(client.app.cursor_pos, 2);
        assert_eq!(client.app.pending_images[0].1, "draft-image");
        assert!(client.app.queued_messages.is_empty() && !client.app.pending_turn);
        assert_eq!(client.remote.next_request_id_for_test(), id + 1);
    });
}

#[test]
fn command_is_discoverable_and_rejects_extra_arguments() {
    isolated(false, async |client| {
        client.app.input = "/jar".into();
        assert!(
            client
                .app
                .command_suggestions()
                .iter()
                .any(|(name, _)| name == "/jarvis")
        );
        client.enter("/help jarvis", "/jarvis on").await;
        let help = &client.app.display_messages().last().unwrap().content;
        for topic in ["/jarvis off", "/jarvis status", "/voice", "espeak-ng"] {
            assert!(help.contains(topic), "missing {topic} from {help}");
        }
        client.enter("/jarvis on now", "Usage: /jarvis").await;
        assert!(!jarvis::enabled());
    });
}

#[test]
fn connected_enter_reports_ready_only_after_ack_and_off_removes_speech() {
    isolated(true, async |client| {
        client.enter("/jarvis status", "Jarvis is off").await;
        client.enter("/jarvis on", "preparing spoken replies").await;
        assert!(client.app.jarvis_speech.is_some());
        assert_eq!(jarvis::reexec_args(), ["--jarvis", "--jarvis-session-only"]);
        assert!(!jarvis::always_on() && !jarvis::screen_enabled());
        let on = client.registration(true).await;
        assert!(!client.remote.jarvis_tools_configured);
        client.enter("/jarvis status", "waiting").await;
        client.ack(on);
        assert!(client.remote.jarvis_tools_configured);
        client.enter("/jarvis status", "voice replies ready").await;
        client.enter("/jarvis", "already enabled").await;
        assert_eq!(client.remote.next_request_id_for_test(), on + 1);

        client.enter("/jarvis off", "Jarvis is off").await;
        assert!(!jarvis::enabled() && client.app.jarvis_speech.is_none());
        assert!(jarvis::reexec_args().is_empty());
        let off = client.registration(false).await;
        client.ack(off);
        assert!(!client.remote.jarvis_tools_configured);
        client.enter("/jarvis status", "Jarvis is off").await;
        assert_eq!(client.remote.next_request_id_for_test(), off + 1);
    });
}

#[test]
fn missing_player_never_advertises_speech() {
    isolated(false, async |client| {
        let next = client.remote.next_request_id_for_test();
        assert!(client.control("jarvis:on:first").await.starts_with("ERR:"));
        client.enter("/jarvis on", "Cannot enable Jarvis").await;
        assert_eq!(client.app.display_messages().last().unwrap().role, "error");
        assert!(!jarvis::enabled() && client.app.jarvis_speech.is_none());
        client.follow_up().await;
        client.enter("/jarvis status", "Jarvis is off").await;
        assert_eq!(client.remote.next_request_id_for_test(), next);
    });
}

#[test]
fn busy_turn_defers_registration_and_off_wins_over_in_flight_on_ack() {
    isolated(true, async |client| {
        client.app.is_processing = true;
        client.app.current_message_id = Some(99);
        let next = client.remote.next_request_id_for_test();
        client.enter("/jarvis", "after this turn").await;
        client.follow_up().await;
        assert_eq!(client.app.current_message_id, Some(99));
        assert_eq!(client.remote.next_request_id_for_test(), next);
        client
            .app
            .handle_server_event(ServerEvent::Done { id: 99 }, &mut client.remote);
        client.follow_up().await;
        let on = client.registration(true).await;

        client.enter("/jarvis off", "Jarvis is off").await;
        assert!(client.app.jarvis_speech.is_none());
        assert_eq!(client.remote.local_tools_request, Some((on, true)));
        client.ack(on);
        assert!(!jarvis::enabled());
        assert_ne!(
            client.app.status_notice().as_deref(),
            Some("Jarvis voice replies ready")
        );
        client.follow_up().await;
        let off = client.registration(false).await;
        client.ack(off);
        client.follow_up().await;
        assert!(!client.remote.jarvis_tools_configured);
        assert_eq!(client.remote.next_request_id_for_test(), off + 1);
    });
}

#[test]
fn slash_opt_in_survives_same_session_but_not_a_switch() {
    isolated(true, async |client| {
        client.enter("/jarvis", "preparing spoken replies").await;
        let on = client.registration(true).await;
        client.ack(on);
        client.session("first");
        client.enter("/jarvis status", "voice replies ready").await;
        client.session("second");
        client.follow_up().await;
        client.enter("/jarvis status", "Jarvis is off").await;
        assert!(client.app.jarvis_speech.is_none());
        assert!(!client.remote.jarvis_tools_configured);
        assert_eq!(client.remote.next_request_id_for_test(), on + 1);
    });
}
