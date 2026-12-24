//! Standalone trusted browser host. No agent IPC, desktop sharing or vault API.
#![forbid(unsafe_code)]

mod display;
mod isolation;
mod origin;
mod pairing;
mod session;
mod transport;
mod wire;

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::{net::SocketAddrV4, path::Path};
use wire::Input;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print an inert review link for a Jcode Mobile message. No access to the browser or phone.
    Request {
        #[arg(value_parser=parse_host)]
        host: String,
    },
    /// Enroll one phone from a trusted terminal. Requires a private IPv4:port.
    Pair { address: SocketAddrV4 },
    /// Remove the approved phone and TLS identity without deleting the profile. Stop the service first.
    Unpair,
    /// Run as the dedicated system user. Manual control only unless shortcuts are enabled explicitly.
    Serve(session::Options),
    /// Child of serve in its private X and D-Bus environment.
    #[command(hide = true)]
    RunDisplay(session::Options),
}

fn parse_host(value: &str) -> Result<String, &'static str> {
    if wire::valid_host(value) {
        Ok(value.to_owned())
    } else {
        Err("expected lowercase hostname only, no URL, IP, path, query or port")
    }
}

fn main() -> Result<()> {
    let cmd = Cli::parse().command;
    if let Command::Request { host } = cmd {
        println!("[Review {host} in Private Firefox](jcode-private://review/{host})");
        return Ok(());
    }
    isolation::account()?;
    let state = Path::new(isolation::STATE);
    if let Command::Serve(_) = cmd {
        // Pairing and the display worker, not this supervisor, hold the lock.
        pairing::Pairing::load(state)?;
        return isolation::launch(state);
    }
    let _guard = isolation::exclusive(state)?;
    match cmd {
        Command::Pair { address } => pairing::pair(state, address),
        Command::Unpair => pairing::unpair(state),
        Command::RunDisplay(options) => session::serve(pairing::Pairing::load(state)?, options),
        _ => unreachable!(),
    }
}
