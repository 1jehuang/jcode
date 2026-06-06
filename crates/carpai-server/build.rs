fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Check if protoc is available — try env var first, then workspace target
    let protoc_path = if let Ok(p) = std::env::var("PROTOC") {
        p
    } else {
        let workspace = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .parent().unwrap().parent().unwrap()
            .join("target").join("protoc-bin").join("bin").join("protoc.exe");
        let s = workspace.to_string_lossy().to_string();
        std::env::set_var("PROTOC", &s);
        s
    };

    if !std::path::Path::new(&protoc_path).exists() {
        println!("cargo:warning=carpai-server: protoc not found — skipping proto compilation");
        return Ok(());
    }

    tonic_build::compile_protos("src/grpc/proto/agent.proto")?;
    tonic_build::compile_protos("src/grpc/proto/session.proto")?;
    tonic_build::compile_protos("src/grpc/proto/tool.proto")?;
    tonic_build::compile_protos("src/grpc/proto/health.proto")?;

    Ok(())
}
