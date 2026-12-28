//! Real Git CLI and git-http-backend on loopback. No user Git configuration,
//! repository, internet access or production token is needed or permitted.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn isolated(dir: &Path, name: &str) -> Command {
    let mut command = Command::new(name);
    command
        .current_dir(dir)
        .env_clear()
        .env("HOME", dir)
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "http:file");
    command
}

async fn backend(stream: TcpStream, dir: &Path, token: &str) -> Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let mut fields = line.split_whitespace();
    let method = fields.next().unwrap();
    let uri = fields.next().unwrap();
    let (path, query) = uri.split_once('?').unwrap_or((uri, ""));
    assert!(path.starts_with("/owner/my-repo.git/"));
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).await?, 0);
        if line == "\r\n" {
            break;
        }
        let (key, value) = line.split_once(':').unwrap();
        headers.insert(key.to_ascii_lowercase(), value.trim().to_owned());
    }
    assert_eq!(
        headers["authorization"],
        format!(
            "Basic {}",
            STANDARD.encode(format!("x-access-token:{token}"))
        )
    );
    assert!(!headers.values().any(|value| value.contains(TICKET)));
    let size = headers
        .get("content-length")
        .map_or(0, |s| s.parse().unwrap());
    let mut body = vec![0; size];
    reader.read_exact(&mut body).await?;
    let mut cgi = isolated(dir, "git");
    cgi.arg("http-backend")
        .env("REQUEST_METHOD", method)
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env("GIT_PROJECT_ROOT", dir)
        .env("REMOTE_USER", "fixture")
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("CONTENT_LENGTH", size.to_string());
    for (http, cgi_var) in [
        ("content-type", "CONTENT_TYPE"),
        ("git-protocol", "HTTP_GIT_PROTOCOL"),
        ("content-encoding", "HTTP_CONTENT_ENCODING"),
    ] {
        if let Some(value) = headers.get(http) {
            cgi.env(cgi_var, value);
        }
    }
    let result = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut child = cgi.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        child.stdin.take().unwrap().write_all(&body)?;
        Ok(child.wait_with_output()?)
    })
    .await??;
    assert!(result.status.success());
    let mut stream = reader.into_inner();
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n")
        .await?;
    stream.write_all(&result.stdout).await?;
    Ok(())
}

#[tokio::test]
async fn sandbox_git_push_clone_fetch_and_expiry_without_laptop_credentials() -> Result<()> {
    exercise(TOKEN, false).await
}

#[tokio::test]
async fn oauth_push_clone_fetch_and_expiry_without_laptop_credentials() -> Result<()> {
    exercise("gho_example_access_fixture_only", false).await
}

#[tokio::test]
async fn linked_computer_turn_can_push_clone_fetch_and_retire_its_git_ticket() -> Result<()> {
    exercise("gho_example_access_fixture_only", true).await
}

async fn exercise(token: &'static str, live_computer: bool) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    assert!(
        isolated(root, "git")
            .args([
                "init",
                "-q",
                "--bare",
                "--initial-branch=main",
                "owner/my-repo.git"
            ])
            .status()?
            .success()
    );
    let upstream = TcpListener::bind("127.0.0.1:0").await?;
    let relay = Relay {
        upstream: Some(upstream.local_addr()?),
        ..Default::default()
    };
    // Stand in for the local TLS terminator. The Git client must never
    // control its own origin, even in this fixture.
    let gateway = listener(root, relay.clone()).await;
    let proxy = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", proxy.local_addr()?);
    let ingress = tokio::spawn(async move {
        while let Ok((socket, _)) = proxy.accept().await {
            tokio::spawn(async move {
                let mut client = BufReader::new(socket);
                let mut line = String::new();
                client.read_line(&mut line).await.unwrap();
                let mut stream = TcpStream::connect(gateway).await.unwrap();
                stream
                    .write_all(format!("{line}X-Forwarded-For: {GUEST}\r\n").as_bytes())
                    .await
                    .unwrap();
                let _ = tokio::io::copy_bidirectional(&mut client, &mut stream).await;
            });
        }
    });
    let dir = root.to_owned();
    let server = tokio::spawn(async move {
        while let Ok((stream, _)) = upstream.accept().await {
            backend(stream, &dir, token).await.unwrap();
        }
    });
    let mut data = envelope();
    data["github"]["token"] = json!(token);
    let (_account, access, guest) = if live_computer {
        let delivery = Arc::new(delivery::Deliveries::default());
        let id = Uuid::new_v4();
        let (account, mut workspace) = workspace("a", "session_live", u64::MAX);
        data["request"] = json!({"command_id": id.to_string(), "session_id":"session_live"});
        delivery
            .phone(
                workspace.tenant().clone(),
                &relay,
                data.to_string().as_bytes(),
            )
            .unwrap();
        let access = delivery.native(&mut workspace, id).unwrap();
        assert!(workspace.github_enabled());
        (account, access, workspace.github_guest(GUEST))
    } else {
        linked(relay.open(data.to_string().as_bytes()).unwrap().1)
    };
    let shell = |script: String| {
        let mut cmd = isolated(root, "bash");
        cmd.args(["-ec", &script]);
        tokio::task::spawn_blocking(move || cmd.output())
    };
    // Exercise a pack larger than Git's 1 MiB default POST buffer. Verify
    // neither a relay URL nor any credential was persisted by git clone.
    let mut script = r#"
        git init -q --initial-branch=main source
        cd source
        git remote add origin https://github.com/owner/my-repo.git
        head -c 1200000 /dev/urandom > file
        git add file
        git commit -qm first
        git push -q origin main
        cd ..
        git clone -q git@github.com:owner/my-repo.git copy
        cmp source/file copy/file
        test "$(git -C copy log -1 --format=%ae)" = '456+dev-owner@users.noreply.github.com'
        test "$(git -C copy config --local remote.origin.url)" = 'git@github.com:owner/my-repo.git'
        ! grep -Ei 'jcgit_|github_pat_|gho_|ghr_|127\.0\.0\.1|authorization' copy/.git/config source/.git/config
    "#.to_string();
    let issued = access.configure(&guest, &mut script, &origin).unwrap();
    assert!(!script.contains(token));
    let output = timeout(Duration::from_secs(60), shell(script)).await???;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    drop(issued);
    let mut fetch = "git -C copy fetch -q origin main".to_owned();
    let second = access.configure(&guest, &mut fetch, &origin).unwrap();
    assert!(shell(fetch.clone()).await??.status.success());
    drop(second);
    assert!(!shell(fetch).await??.status.success());
    ingress.abort();
    server.abort();
    Ok(())
}
