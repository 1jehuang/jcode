//! FFmpeg 6+ supports both seekable `fd:` input and per-packet stats. Using
//! stdin as the *only* input protocol forbids nested local paths and URLs,
//! without breaking MP4 files with an index at the end (as `pipe:` would).

use super::{MAX_PIXELS, TIMEOUT, TOO_LARGE, UNREADABLE};
use anyhow::{Context, Result, ensure};
use std::{fmt, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

const FORMATS: &str = "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,mpeg,mpegvideo,flv,asf";
const CODECS: &str = concat!(
    "h264,hevc,mpeg4,mpeg1video,mpeg2video,mjpeg,prores,av1,libdav1d,libaom-av1,vp8,vp9,",
    "flv,vp6f,wmv1,wmv2,wmv3,vc1,wmapro,wmav1,wmav2,mp2,mp2float,",
    "aac,opus,libopus,vorbis,mp3,mp3float,ac3,eac3,alac,flac,pcm_s16le,pcm_s24le,pcm_s32le,pcm_f32le"
);
const STORAGE: &str = "Could not prepare private video storage.";
const INSTALL: Unavailable = Unavailable(
    "Video decoding requires FFmpeg 6 or newer with ffmpeg and ffprobe on PATH and fd input support.",
);

#[derive(Debug)]
pub(super) struct Unavailable(pub(super) &'static str);

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Unavailable {}

#[derive(Clone, Copy)]
pub(super) enum Tool {
    Probe,
    Decode,
}

impl Tool {
    pub(super) fn executable(self) -> Result<PathBuf> {
        let name = match self {
            Self::Probe => "ffprobe",
            Self::Decode => "ffmpeg",
        };
        let path = jcode_env::var_os("PATH").ok_or(INSTALL)?;
        let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        // Resolve before clearing the environment. Do not search the project
        // or accept a script, path or command from the video or model call.
        std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(&file))
            .find(|path| path.is_file())
            .ok_or_else(|| INSTALL.into())
    }
}

pub(super) struct Input {
    directory: tempfile::TempDir,
    probe: PathBuf,
    decoder: PathBuf,
}

impl Input {
    pub(super) async fn new(bytes: &[u8]) -> Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("jcode-video-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let input = Self {
            probe: Tool::Probe.executable()?,
            decoder: Tool::Decode.executable()?,
            directory: builder.tempdir().map_err(|_| anyhow::anyhow!(STORAGE))?,
        };
        for tool in [Tool::Probe, Tool::Decode] {
            let mut check = input.program(tool);
            check.args(["-hide_banner", "-protocols"]);
            let (out, _) = run(check, 8192).await.map_err(|_| INSTALL)?;
            ensure!(
                out.split(|b| b.is_ascii_whitespace())
                    .any(|name| name == b"fd"),
                INSTALL
            );
        }
        let mut options = tokio::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options
            .open(input.directory.path().join("input"))
            .await
            .map_err(|_| anyhow::anyhow!(STORAGE))?;
        file.write_all(bytes)
            .await
            .map_err(|_| anyhow::anyhow!(STORAGE))?;
        file.flush().await.map_err(|_| anyhow::anyhow!(STORAGE))?;
        Ok(input)
    }

    fn program(&self, tool: Tool) -> Command {
        let executable = match tool {
            Tool::Probe => &self.probe,
            Tool::Decode => &self.decoder,
        };
        // Additional whole-process caps where util-linux is available. The
        // portable decoder limits below are mandatory on every platform.
        #[cfg(target_os = "linux")]
        let mut command = if std::path::Path::new("/usr/bin/prlimit").is_file() {
            let mut cmd = jcode_env::tokio_command("/usr/bin/prlimit");
            cmd.args([
                "--as=1073741824",
                "--cpu=10",
                "--core=0",
                "--fsize=0",
                "--nofile=96",
                "--",
            ])
            .arg(executable);
            cmd
        } else {
            jcode_env::tokio_command(executable)
        };
        #[cfg(not(target_os = "linux"))]
        let mut command = jcode_env::tokio_command(executable);
        command
            .env_clear()
            .current_dir(self.directory.path())
            .stdin(Stdio::null());
        command
    }

    pub(super) async fn command(&self, tool: Tool) -> Result<Command> {
        let mut cmd = self.program(tool);
        let file = tokio::fs::File::open(self.directory.path().join("input"))
            .await
            .map_err(|_| anyhow::anyhow!(STORAGE))?;
        cmd.stdin(file.into_std().await).args([
            "-hide_banner",
            "-loglevel",
            "quiet",
            "-cpucount",
            "1",
            "-threads",
            "1",
            "-max_alloc",
            "134217728",
            "-max_pixels",
            &MAX_PIXELS.to_string(),
            "-max_streams",
            "16",
            "-probesize",
            "4194304",
            "-analyzeduration",
            "5000000",
            "-protocol_whitelist",
            "fd",
            "-format_whitelist",
            FORMATS,
            "-codec_whitelist",
        ]);
        // ffprobe opens *all* streams before selecting any, including the
        // optional timed-text track of a captioned MP4. Only the probe needs
        // it. Frame/audio extraction still maps one approved A/V stream.
        match tool {
            Tool::Probe => cmd.arg(format!("{CODECS},mov_text")),
            Tool::Decode => cmd.arg(CODECS).args([
                "-nostdin",
                "-xerror",
                "-filter_threads",
                "1",
                "-filter_complex_threads",
                "1",
            ]),
        };
        Ok(cmd)
    }
}

async fn bounded(pipe: impl AsyncRead + Unpin, limit: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    pipe.take(limit as u64 + 1)
        .read_to_end(&mut data)
        .await
        .map_err(|_| anyhow::anyhow!(UNREADABLE))?;
    ensure!(data.len() <= limit, TOO_LARGE);
    Ok(data)
}

// Drain both pipes concurrently. A timeout, cancellation, or overflow drops
// the child immediately instead of waiting for unbounded output or a full pipe.
pub(super) async fn run(mut cmd: Command, limit: usize) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut child = cmd
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| INSTALL)?;
    let stdout = child.stdout.take().context(UNREADABLE)?;
    let stderr = child.stderr.take().context(UNREADABLE)?;
    tokio::time::timeout(Duration::from_secs(12), async {
        let (data, stats) = futures::try_join!(bounded(stdout, limit), bounded(stderr, 16384))?;
        let status = child
            .wait()
            .await
            .map_err(|_| anyhow::anyhow!(UNREADABLE))?;
        ensure!(status.success(), UNREADABLE);
        Ok((data, stats))
    })
    .await
    .map_err(|_| anyhow::anyhow!(TIMEOUT))?
}
