FROM rust:1.85-slim-bookworm AS builder

WORKDIR /app
COPY . .

RUN apt-get update && apt-get install -y protobuf-compiler && rm -rf /var/lib/apt/lists/*

# Build carpai-server binary
RUN cargo build --release --no-default-features --features "server,enterprise" --bin jcode-server

FROM debian:bookworm-slim
WORKDIR /app

RUN apt-get update && apt-get install -y ca-certificates && rm -rf /var/lib/apt/lists/*

COPY --from=builder /app/target/release/jcode-server /app/jcode-server
COPY config/enterprise.toml /app/config/enterprise.toml

EXPOSE 8080 9090 50051

ENTRYPOINT ["/app/jcode-server"]
CMD ["--config", "/app/config/enterprise.toml"]
