fn main() -> Result<(), Box<dyn std::error::Error>> {
    tonic_build::configure()
        .build_server(false)
        .compile_protos(
            &[
                "../../crates/carpai-server/proto/agent.proto",
                "../../crates/carpai-server/proto/session.proto",
                "../../crates/carpai-server/proto/tool.proto",
                "../../crates/carpai-server/proto/health.proto",
            ],
            &["../../crates/carpai-server/proto"],
        )?;
    Ok(())
}
