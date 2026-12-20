//! Standalone layout-only companion for running older Jcode daemons.

#[cfg(target_os = "linux")]
#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    use jcode_base::mobile_sync::niri;
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [] => niri::run().await,
        [option] if option == "--check" || option == "--verify" => {
            let summary = niri::summary(option == "--verify").await.map_err(|_| {
                anyhow::anyhow!("check niri, mobile sync status and Jcode account login")
            })?;
            println!("{summary}");
        }
        _ => anyhow::bail!("usage: jcode-niri-layout [--check | --verify]"),
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("jcode-niri-layout requires Linux and niri");
}
