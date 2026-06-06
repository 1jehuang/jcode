fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Check if protoc is available (env var → PATH → workspace target)
    let protoc_path = std::env::var("PROTOC").ok().unwrap_or_else(|| {
        let workspace_protoc = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent().unwrap().parent().unwrap()
            .join("target").join("protoc-bin").join("bin").join("protoc.exe");
        if workspace_protoc.exists() {
            workspace_protoc.to_string_lossy().to_string()
        } else {
            "protoc".to_string()
        }
    });
    let protoc_available = std::path::Path::new(&protoc_path).exists() 
        || std::process::Command::new("protoc").arg("--version").output().is_ok();

    if !protoc_available {
        println!("cargo:warning=carpai-server: protoc not found — skipping proto compilation");
        return Ok(());
    }

    std::env::set_var("PROTOC", &protoc_path);

    // Compile protobuf files and generate Rust code
    tonic_build::compile_protos("src/grpc/proto/agent.proto")?;
    tonic_build::compile_protos("src/grpc/proto/session.proto")?;
    tonic_build::compile_protos("src/grpc/proto/tool.proto")?;
    tonic_build::compile_protos("src/grpc/proto/health.proto")?;

    Ok(())
}
