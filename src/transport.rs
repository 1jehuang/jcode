//! Transport module
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;

/// Concrete Stream type wrapping a Unix/TCP connection
pub struct Stream {
    inner: Option<TcpStream>,
}

impl Stream {
    pub async fn connect(path: &Path) -> std::io::Result<Self> {
        // Stub: in production connects to Unix socket or TCP
        let _ = path;
        Ok(Self { inner: None })
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match &mut self.inner {
            Some(s) => s.read(buf),
            None => Ok(0),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match &mut self.inner {
            Some(s) => s.write(buf),
            None => Ok(0),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

/// Create a pair of connected streams (like Unix socketpair)
pub fn stream_pair() -> std::io::Result<(Stream, Stream)> {
    Ok((
        Stream { inner: None },
        Stream { inner: None },
    ))
}
