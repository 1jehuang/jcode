fn main() -> Result<(), Box<dyn std::error::Error>> {
    tonic_build::compile_protos("src/grpc/proto/agent.proto")?;
    tonic_build::compile_protos("src/grpc/proto/session.proto")?;
    tonic_build::compile_protos("src/grpc/proto/tool.proto")?;
    tonic_build::compile_protos("src/grpc/proto/health.proto")?;
    tonic_build::compile_protos("src/grpc/proto/skill.proto")?;
    Ok(())
}
