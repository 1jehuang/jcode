use crate::{
    Input,
    isolation::{Browser, Start},
    origin::{Document, Site},
    pairing::Pairing,
    transport::{Channel, Purpose},
    wire::{self, Request, Shortcut, Status},
};
use anyhow::{Result, ensure};
use std::{
    net::{IpAddr, TcpListener},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const MAX_SESSION: Duration = Duration::from_secs(15 * 60);
const IDLE: Duration = Duration::from_secs(120);
const LAST_VIEW: Duration = Duration::from_secs(4);

#[derive(clap::Args)]
pub struct Options {
    /// Enable the user's Ctrl+Shift+U extension menu on focused HTTPS pages (not fill).
    #[arg(long)]
    pub vault_menu: bool,
    /// Enable Ctrl+Shift+7 setup on about:addons and last-card fill on this exact HTTPS hostname. Repeat for multiple sites.
    #[arg(long, value_parser=crate::parse_host, value_name="HOST")]
    pub last_card_on: Vec<String>,
    /// Enable Ctrl+Shift+8 setup on about:addons and last-identity fill on this exact HTTPS hostname. Repeat for multiple sites.
    #[arg(long, value_parser=crate::parse_host, value_name="HOST")]
    pub last_identity_on: Vec<String>,
    /// Enable one offline demo order with fake data only. Never uses a live wallet or a store.
    #[arg(long)]
    pub sandbox_checkout: bool,
}

/// Separate a small bounded set of TLS handshakes from the exclusive browser.
/// Unauthenticated peers never start Firefox, take its lock, or see a frame.
pub fn serve(pairing: Pairing, options: Options) -> Result<()> {
    let (listener, tls) = pairing.listener()?;
    let server = Server {
        listener,
        tls,
        phone: pairing.phone.clone(),
        options,
        browser: Mutex::new(()),
    };
    drop(pairing);
    thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| server.accept());
        }
        server.accept()
    })
}
struct Server {
    listener: TcpListener,
    tls: Arc<rustls::ServerConfig>,
    phone: Vec<u8>,
    options: Options,
    browser: Mutex<()>,
}
impl Server {
    fn accept(&self) -> Result<()> {
        loop {
            let (sock, peer) = self.listener.accept()?;
            if !matches!(peer.ip(),IpAddr::V4(ip) if wire::local(ip)) {
                continue;
            }
            let end = Instant::now() + Duration::from_secs(45);
            let Ok(mut conn) = Channel::accept(sock, self.tls.clone(), end) else {
                continue;
            };
            if conn
                .authorize(Purpose::Session { phone: &self.phone }, end)
                .is_err()
            {
                continue;
            }
            let Ok(_lease) = self.browser.try_lock() else {
                continue;
            };
            // Each authenticated session owns its browser. Dropping the lease
            // also closes any form, including on loss of the network or app.
            let _ = run(&mut conn, &self.options, &self.phone);
        }
    }
}

#[derive(PartialEq, Eq)]
struct Target {
    window: u32,
    document: Option<Document>,
}
impl Target {
    fn sample(browser: &Browser) -> Result<Self> {
        let window = browser.display.focused_window()?;
        let document = browser.inspector.current().ok();
        ensure!(browser.display.focused_window()? == window, "focus changed");
        Ok(Self { window, document })
    }
    fn host(&self) -> Option<&str> {
        match &self.document.as_ref()?.site {
            Site::Https(host) => Some(host),
            Site::Addons(_) => None,
        }
    }
    fn shortcuts(
        &self,
        options: &Options,
        sole_browser: bool,
        supports_identity: bool,
    ) -> (bool, Shortcut) {
        // Never send the menu chord into the shortcut editor. That would
        // bind a command to a key that does not require a fresh approval.
        let Some(doc) = self.document.as_ref().filter(|_| sole_browser) else {
            return (false, Shortcut::Off);
        };
        match &doc.site {
            Site::Https(host) if doc.focused => (
                options.vault_menu,
                Shortcut::Page {
                    card: options.last_card_on.contains(host),
                    identity: supports_identity && options.last_identity_on.contains(host),
                },
            ),
            Site::Addons(Some(_)) if !doc.focused => (
                false,
                Shortcut::Setup {
                    card: !options.last_card_on.is_empty(),
                    identity: supports_identity && !options.last_identity_on.is_empty(),
                },
            ),
            _ => (false, Shortcut::Off),
        }
    }
}

struct View {
    seq: u32,
    target: Target,
    stable: bool,
    vault: bool,
    shortcut: Shortcut,
    pixels: [u8; 32],
    sent: Instant,
}
impl View {
    fn input(&self, cmd: Input<'_>, session: &mut Session<'_>, end: Instant) -> Result<Status> {
        let browser = session.browser;
        if !self.stable
            || self.sent.elapsed() > LAST_VIEW
            || Target::sample(browser)? != self.target
        {
            return Ok(Status::Stale);
        }
        let mut end = end;
        match cmd {
            Input::Card | Input::AssignCard | Input::Identity | Input::AssignIdentity => {
                let phone = session.phone;
                let seq = self.seq;
                let proof = match (cmd, self.shortcut, self.target.host()) {
                    (Input::Card, Shortcut::Page { card: true, .. }, Some(host)) => {
                        Purpose::Card { phone, seq, host }
                    }
                    (Input::AssignCard, Shortcut::Setup { card: true, .. }, None) => {
                        Purpose::AssignCard { phone, seq }
                    }
                    (Input::Identity, Shortcut::Page { identity: true, .. }, Some(host)) => {
                        Purpose::Identity { phone, seq, host }
                    }
                    (Input::AssignIdentity, Shortcut::Setup { identity: true, .. }, None) => {
                        Purpose::AssignIdentity { phone, seq }
                    }
                    _ => return Ok(Status::Unavailable),
                };
                if !browser
                    .display
                    .shortcut_matches(self.target.window, self.pixels)?
                {
                    return Ok(Status::Stale);
                }
                // A biometric interrupt may suspend the UI, not extend the
                // lifetime of a review or change its purpose or destination.
                end = end.min(self.sent + Duration::from_secs(30));
                session.conn.authorize(proof, end)?;
                if Target::sample(browser)? != self.target {
                    return Ok(Status::Stale);
                }
            }
            Input::Vault if !self.vault => return Ok(Status::Unavailable),
            _ => {}
        }
        ensure!(Instant::now() < end, "expired");
        if !browser
            .display
            .input(cmd, self.target.window, self.pixels)?
        {
            return Ok(Status::Stale);
        }
        Ok(
            if matches!(
                cmd,
                Input::Card
                    | Input::AssignCard
                    | Input::Identity
                    | Input::AssignIdentity
                    | Input::Vault
            ) {
                Status::Sent
            } else {
                Status::Ready
            },
        )
    }
}
struct Session<'a> {
    conn: &'a mut Channel,
    browser: &'a Browser,
    phone: &'a [u8],
}

/// This is a separate, terminal session, not a frame action. No browser,
/// credentials, merchant URL, or user-supplied price enters this path.
fn demo(conn: &mut Channel, phone: &[u8], enabled: bool, end: Instant) -> Result<()> {
    use crate::{
        isolation::STATE,
        sandbox::{self, Status as Order},
    };
    if !enabled {
        return conn.send(b"demo:disabled", end);
    }
    let receipt = sandbox::run(std::path::Path::new(STATE), |quote, deadline| {
        ensure!(quote == sandbox::OFFER.as_bytes(), "unknown test quote");
        conn.authorize(Purpose::Sandbox { phone }, deadline.min(end))?;
        Ok(())
    })?;
    conn.send(
        match receipt {
            Order::Confirmed => b"demo:confirmed",
            Order::AlreadyConfirmed => b"demo:already-confirmed",
            Order::Unknown => b"demo:unknown",
        },
        end,
    )
}

fn run(conn: &mut Channel, options: &Options, phone: &[u8]) -> Result<()> {
    let start = Instant::now();
    let mut last_input = start;
    conn.send(b"K", start + MAX_SESSION)?;
    let first = conn.receive(start + IDLE)?;
    let (visit, supports_identity) = match wire::request(&first)? {
        Request::Frame => (Start::Blank, false),
        Request::Open(host) => (Start::Host(host), false),
        Request::IdentityStart(host) => (host.map_or(Start::Blank, Start::Host), true),
        Request::Listing(item) if item.sandbox() => {
            return demo(conn, phone, options.sandbox_checkout, start + IDLE);
        }
        Request::Listing(item) => (Start::Item(item), true),
        _ => return Ok(()),
    };
    // An optional nominated site is passed at *startup*, never typed into
    // the address bar of a live document. No tab state is copied from Jcode.
    let browser = Browser::start(visit)?;
    let mut session = Session {
        conn,
        browser: &browser,
        phone,
    };
    let mut seq = 1;
    let mut status = Status::Ready;
    let mut poll_target = None;
    loop {
        let end = (start + MAX_SESSION).min(last_input + IDLE);
        let previous = {
            let before = Target::sample(&browser)?;
            let snapshot = browser.display.snapshot()?;
            let mut target = Target::sample(&browser)?;
            ensure!(snapshot.window == target.window, "focus changed");
            let stable = before == target;
            if !stable {
                target.document = None;
            }
            // A phone can hold one action during a poll. A new document,
            // route or focused shortcut entry must break that hold even
            // when the host, capabilities and compressed picture look equal.
            if poll_target
                .take()
                .is_some_and(|last| !stable || last != target)
            {
                status = Status::Stale;
            }
            let (vault, shortcut) =
                target.shortcuts(options, snapshot.sole_browser, supports_identity);
            let response =
                wire::frame(seq, status, vault, shortcut, target.host(), &snapshot.jpeg)?;
            session.conn.send(&response, end)?;
            View {
                seq,
                target,
                stable,
                vault,
                shortcut,
                pixels: snapshot.pixels,
                sent: Instant::now(),
            }
        };
        let packet = session.conn.receive(end)?;
        status = match wire::request(&packet)? {
            Request::Close => return Ok(()),
            Request::Open(_) | Request::IdentityStart(_) | Request::Listing(_) => {
                anyhow::bail!("already started")
            }
            Request::Frame => {
                poll_target = Some(previous.target);
                if previous.stable {
                    Status::Ready
                } else {
                    Status::Stale
                }
            }
            Request::OnFrame(n, _) if n != seq => Status::Stale,
            Request::OnFrame(_, cmd) => {
                let result = previous.input(cmd, &mut session, end)?;
                if matches!(result, Status::Sent | Status::Ready) {
                    last_input = Instant::now();
                    thread::sleep(Duration::from_millis(45));
                }
                result
            }
        };
        seq = seq
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("sequence exhausted"))?;
    }
}
