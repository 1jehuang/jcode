//! Transport module
use async_trait::async_trait;

#[async_trait]
pub trait TransportStream: Send + Sync {
    async fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize>;
    async fn write(&mut self, buf: &[u8]) -> std::io::Result<usize>;
}
pub use TransportStream as Stream;

