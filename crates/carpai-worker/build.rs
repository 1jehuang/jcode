fn main() {
    let proto_path = "../../proto/parallax.proto";
    if std::path::Path::new(proto_path).exists() {
        tonic_build::compile_protos(proto_path).unwrap_or_else(|e| {
            panic!("Failed to compile {}: {}", proto_path, e);
        });
    }
}
