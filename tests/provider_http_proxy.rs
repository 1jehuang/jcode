use std::process::Command;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[tokio::test]
async fn provider_http_respects_socks_and_no_proxy() {
    // The shared client reads proxy settings once. Use a fresh process per case
    // so no test changes the environment of another test.
    if let Ok(port) = std::env::var("JCODE_TEST_PROXY_PORT") {
        let host = std::env::var("JCODE_TEST_PROXY_HOST").unwrap();
        let url = format!("http://{host}:{}/", port.parse::<u16>().unwrap());
        let client = jcode_provider_core::shared_http_client();
        let response = client
            .get(url)
            .timeout(Duration::from_secs(10))
            .send()
            .await;
        assert_eq!(response.unwrap().status(), 204);
        return;
    }

    // `.invalid` never resolves locally, so it only works if the proxy gets the name.
    for (variable, host, bypass) in [
        ("HTTP_PROXY", "provider.invalid", ""),
        ("ALL_PROXY", "provider.invalid", ""),
        ("HTTP_PROXY", "127.0.0.1", "127.0.0.1"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "provider_http_respects_socks_and_no_proxy"])
            .env("JCODE_TEST_PROXY_PORT", addr.port().to_string())
            .env("JCODE_TEST_PROXY_HOST", host)
            .env_remove("REQUEST_METHOD")
            .env_remove("ALL_PROXY")
            .env_remove("all_proxy")
            .env_remove("HTTP_PROXY")
            .env_remove("http_proxy")
            .env_remove("no_proxy")
            .env(variable, format!("socks5h://{addr}"))
            .env("NO_PROXY", bypass)
            .spawn()
            .unwrap();

        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(20), listener.accept())
            .await
            .unwrap()
            .unwrap();
        if bypass.is_empty() {
            // Accept anonymous SOCKS5 and check that CONNECT carries the hostname.
            let mut greeting = [0; 3];
            socket.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 1, 0]);
            socket.write_all(&[5, 0]).await.unwrap();

            let [hi, lo] = addr.port().to_be_bytes();
            let mut expected = vec![5, 1, 0, 3, host.len() as u8];
            expected.extend(host.as_bytes());
            expected.extend([hi, lo]);
            let mut connect = vec![0; expected.len()];
            socket.read_exact(&mut connect).await.unwrap();
            assert_eq!(connect, expected);
            socket
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, hi, lo])
                .await
                .unwrap();
        }

        let mut request = [0; 16];
        socket.read_exact(&mut request).await.unwrap();
        assert_eq!(&request, b"GET / HTTP/1.1\r\n");
        socket
            .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
            .await
            .unwrap();
        assert!(child.wait().unwrap().success());
    }
}
