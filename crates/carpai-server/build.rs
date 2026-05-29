fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Check if protoc is available
    let protoc_available = std::env::var("PROTOC")
        .map(|p| std::path::Path::new(&p).exists())
        .unwrap_or_else(|_| std::process::Command::new("protoc").arg("--version").output().is_ok());

    if !protoc_available {
        println!("cargo:warning=carpai-server: protoc not found — skipping proto compilation");
        return Ok(());
    }

    // Compile protobuf files and generate Rust code
    tonic_build::compile_protos("src/grpc/proto/agent.proto")?;
    tonic_build::compile_protos("src/grpc/proto/session.proto")?;
    tonic_build::compile_protos("src/grpc/proto/tool.proto")?;
    tonic_build::compile_protos("src/grpc/proto/health.proto")?;

    Ok(())
}
