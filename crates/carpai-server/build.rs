fn main() -> Result<(), Box<dyn std::error::Error>> {
    let protoc = std::env::var("PROTOC").unwrap_or_else(|_| "protoc".to_string());
    let available = std::process::Command::new(&protoc).arg("--version").output().is_ok();

    if !available {
        println!("cargo:warning=carpai-server: protoc not found — skipping proto compilation");
        return Ok(());
    }

    unsafe { std::env::set_var("PROTOC", &protoc); }

    tonic_build::compile_protos("src/grpc/proto/agent.proto")?;
    tonic_build::compile_protos("src/grpc/proto/session.proto")?;
    tonic_build::compile_protos("src/grpc/proto/tool.proto")?;
    tonic_build::compile_protos("src/grpc/proto/health.proto")?;

    Ok(())
}
