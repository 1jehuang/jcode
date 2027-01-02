use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use std::io::{Read, Write};

#[derive(Subcommand, Debug)]
pub(crate) enum Action {
    /// List peer names from the user configuration without connecting
    List,
    /// Fetch the peer's Agent Card
    Discover { peer: String },
    /// Submit a message and print the final JSON result
    Send {
        peer: String,
        /// Use - to read the message from stdin
        message: String,
        /// Write streaming updates as newline-delimited JSON to stderr
        #[arg(long)]
        stream: bool,
        /// Continue a conversation
        #[arg(long)]
        context_id: Option<String>,
        /// Respond to a task requesting additional input
        #[arg(long)]
        task_id: Option<String>,
    },
    /// Query a remote task
    Get { peer: String, task_id: String },
    /// Request cancellation of a remote task
    Cancel { peer: String, task_id: String },
    /// Listen on loopback only. Requires JCODE_A2A_SERVER_TOKEN
    Serve {
        #[arg(long, default_value_t = 9900)]
        port: u16,
    },
}

fn read_message(input: impl Read) -> Result<String> {
    const LIMIT: u64 = 1024 * 1024;
    let mut text = String::new();
    input.take(LIMIT + 1).read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= LIMIT, "message exceeds 1 MiB");
    ensure!(!text.trim().is_empty(), "message cannot be empty");
    Ok(text)
}

pub(super) async fn run(
    action: Action,
    provider: &super::provider_init::ProviderChoice,
    model: Option<&str>,
) -> Result<()> {
    let (peer, method, message, task, context) = match action {
        Action::Serve { port } => {
            let token = jcode_env::var("JCODE_A2A_SERVER_TOKEN")
                .context("set JCODE_A2A_SERVER_TOKEN to a random bearer token")?;
            ensure!(
                token.len() >= 32 && token.bytes().all(|b| b.is_ascii_graphic()),
                "JCODE_A2A_SERVER_TOKEN must contain at least 32 visible ASCII characters"
            );
            return super::a2a_server::serve(port, token, provider, model).await;
        }
        Action::List => {
            let names = crate::tool::list_a2a_peers()?;
            writeln!(
                std::io::stdout().lock(),
                "{}",
                serde_json::to_string(&names)?
            )?;
            return Ok(());
        }
        Action::Discover { peer } => (peer, "discover", None, None, None),
        Action::Get { peer, task_id } => (peer, "get", None, Some(task_id), None),
        Action::Cancel { peer, task_id } => (peer, "cancel", None, Some(task_id), None),
        Action::Send {
            peer,
            message,
            stream,
            task_id,
            context_id,
        } => {
            let text = if message == "-" {
                read_message(std::io::stdin().lock())?
            } else {
                read_message(message.as_bytes())?
            };
            (
                peer,
                if stream { "stream" } else { "send" },
                Some(text),
                task_id,
                context_id,
            )
        }
    };
    let peer = crate::tool::resolve_a2a_peer(&peer)?;
    let result = crate::a2a::request(
        &peer.endpoint,
        peer.token.as_deref(),
        method,
        message.as_deref(),
        task.as_deref(),
        context.as_deref().or(peer.default_context_id.as_deref()),
        &|event| {
            let _ = writeln!(std::io::stderr().lock(), "{event}");
        },
    )
    .await?;
    writeln!(std::io::stdout().lock(), "{result}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a2a_stdin_is_bounded_and_preserves_formatting() {
        assert_eq!(read_message("a\nb\n".as_bytes()).unwrap(), "a\nb\n");
        assert!(read_message(" \n".as_bytes()).is_err());
        assert!(read_message(std::io::repeat(b'a')).is_err());
    }
}
