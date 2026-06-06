fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Check if protoc is available (env var → PATH → workspace target)
    let protoc_path = if let Ok(p) = std::env::var("PROTOC") { p } else {
        let workspace_root = std::path::Path::new(file!()).parent().unwrap().parent().unwrap().parent().unwrap();
        let workspace_protoc = workspace_root.join("target").join("protoc-bin").join("bin").join("protoc.exe");
        std::env::set_var("PROTOC", workspace_protoc.to_str().unwrap_or("protoc"));
        workspace_protoc.to_string_lossy().to_string()
    };

    let protoc_available = std::path::Path::new(&protoc_path).exists();
    if !protoc_available {
        println!("cargo:warning=carpai-server: protoc not found — skipping proto compilation");
        return Ok(());
    }

    tonic_build::compile_protos("src/grpc/proto/agent.proto")?;
    tonic_build::compile_protos("src/grpc/proto/session.proto")?;
    tonic_build::compile_protos("src/grpc/proto/tool.proto")?;
    tonic_build::compile_protos("src/grpc/proto/health.proto")?;

    Ok(())
}
