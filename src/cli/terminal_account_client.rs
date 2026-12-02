use super::*;
use crate::tui::backend::{RemoteConnection, RemoteRead, StartupAccounts};
use std::sync::Arc;

pub(super) async fn run(
    accounts: Vec<String>,
    model: Option<String>,
    resume: Option<String>,
) -> Result<()> {
    let client = id::new_id("client");
    let startup = Arc::new(StartupAccounts::new(accounts, model));
    let mut remote = RemoteConnection::connect_with_startup(
        resume.as_deref(),
        Some(&client),
        false,
        None,
        false,
        None,
        Some(startup),
    )
    .await?;
    println!("Connected to J-Code server");
    println!("Type your message, or 'quit' to exit.\n");
    loop {
        print!("> ");
        io::stdout().flush()?;
        let mut input = String::new();
        if io::stdin().read_line(&mut input)? == 0 {
            break;
        }
        let input = input.trim();
        if matches!(input, "quit" | "exit") {
            break;
        }
        if input.is_empty() {
            continue;
        }
        let id = remote.send_message(input.into()).await?;
        loop {
            match remote.next_event().await {
                RemoteRead::Event(event) => {
                    if emit_terminal_client_event(&mut io::stdout(), event, id)? {
                        break;
                    }
                }
                RemoteRead::Disconnected(reason) => anyhow::bail!("Connection ended: {reason:?}"),
            }
        }
        println!();
    }
    Ok(())
}
