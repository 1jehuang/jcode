//! Read only Firefox's chrome -> visible document boundary on the private bus.
//! Never inspect page fields, text, labels, titles, frame contents or history.
//! Unexpected Firefox versions/layouts fail closed to manual control.
use crate::{transport, wire};
use anyhow::{Result, ensure};
use std::{collections::HashMap, time::Duration};
use zbus::{
    blocking::{Connection, connection::Builder},
    zvariant::OwnedObjectPath,
};
use zeroize::Zeroizing;

const ROOT: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
// AT-SPI2 AtspiRole and AtspiStateType from atspi-constants.h. Do not
// compare localized role names or any script-controllable window title.
const FRAME: u32 = 23;
const PANEL: u32 = 39;
const SCROLL_PANE: u32 = 49;
const INTERNAL_FRAME: u32 = 28;
const DOCUMENT_WEB: u32 = 95;
const VISIBLE: u32 = (1 << 25) | (1 << 30); // showing AND visible
const INVALID: u32 = (1 << 3) | (1 << 6) | (1 << 27); // busy, defunct or stale
const ACTIVE: u32 = 1 << 1;
const FOCUSED: u32 = 1 << 12;

#[derive(PartialEq, Eq)]
pub enum Site {
    Https(String),
    // The opaque object identity pins the selected shortcut row across Face ID.
    Addons(Option<OwnedObjectPath>),
}

#[derive(PartialEq, Eq)]
pub struct Document {
    pub site: Site,
    id: OwnedObjectPath,
    location: [u8; 32], // detect even a same-host route change, never retain the URL
    pub focused: bool,
}

fn https_host(raw: &str) -> Result<String> {
    ensure!(
        raw.len() <= 16384 && raw.starts_with("https://"),
        "not HTTPS"
    );
    let url = url::Url::parse(raw)?;
    let host = url.host_str().unwrap_or_default();
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && wire::valid_host(host)
            && raw[8..].split(['/', '?', '#']).next() == Some(host),
        "unsafe authority"
    );
    Ok(host.to_owned())
}

type Node = (String, OwnedObjectPath);

pub struct Inspector {
    bus: Connection,
    pid: u32,
}

impl Inspector {
    pub fn connect(address: &str, pid: u32) -> Result<Self> {
        let bus = Builder::address(address)?
            .method_timeout(Duration::from_millis(250))
            .build()?;
        Ok(Self { bus, pid })
    }
    fn browser(&self) -> Result<String> {
        let apps: Vec<Node> = self
            .bus
            .call_method(
                Some("org.a11y.atspi.Registry"),
                ROOT,
                Some(ACCESSIBLE),
                "GetChildren",
                &(),
            )?
            .body()
            .deserialize()?;
        ensure!(apps.len() <= 16, "unexpected app count");
        for (name, path) in apps {
            if !name.starts_with(':') || path.as_str() != ROOT {
                continue;
            }
            let pid: u32 = self
                .bus
                .call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "GetConnectionUnixProcessID",
                    &(name.as_str(),),
                )?
                .body()
                .deserialize()?;
            if pid == self.pid {
                return Ok(name);
            }
        }
        anyhow::bail!("Firefox not ready")
    }
    fn child(&self, app: &str, parent: &str, kind: u32) -> Result<(OwnedObjectPath, u32)> {
        let children: Vec<Node> = self
            .bus
            .call_method(Some(app), parent, Some(ACCESSIBLE), "GetChildren", &())?
            .body()
            .deserialize()?;
        ensure!(children.len() <= 96, "unexpected chrome layout");
        let mut found = None;
        for (name, path) in children {
            ensure!(name == app, "unexpected document owner");
            let role: u32 = self
                .bus
                .call_method(Some(app), path.as_str(), Some(ACCESSIBLE), "GetRole", &())?
                .body()
                .deserialize()?;
            if role != kind {
                continue;
            }
            let state: Vec<u32> = self
                .bus
                .call_method(Some(app), path.as_str(), Some(ACCESSIBLE), "GetState", &())?
                .body()
                .deserialize()?;
            let Some(&bits) = state.first() else {
                anyhow::bail!("no state")
            };
            if bits & VISIBLE != VISIBLE {
                continue;
            }
            ensure!(
                found.is_none() && bits & INVALID == 0 && (role != FRAME || bits & ACTIVE != 0),
                "ambiguous or loading chrome"
            );
            found = Some((path, bits));
        }
        found.ok_or_else(|| anyhow::anyhow!("no visible chrome child"))
    }
    /// Firefox reports the requested https: DocURL even on a certificate
    /// interstitial. Require the browser chrome's own positive security state.
    /// Only visit the actual window's toolbar, never the web document subtree.
    fn secure_indicator(&self, app: &str, window: &OwnedObjectPath) -> Result<()> {
        let mut node = window.clone();
        for wanted in ["nav-bar", "urlbar", "trust-icon-container"] {
            let children: Vec<Node> = self
                .bus
                .call_method(
                    Some(app),
                    node.as_str(),
                    Some(ACCESSIBLE),
                    "GetChildren",
                    &(),
                )?
                .body()
                .deserialize()?;
            ensure!(children.len() <= 96, "unexpected toolbar layout");
            let mut found = None;
            for (owner, path) in children {
                ensure!(owner == app, "unexpected toolbar owner");
                let attrs: HashMap<String, String> = self
                    .bus
                    .call_method(
                        Some(app),
                        path.as_str(),
                        Some(ACCESSIBLE),
                        "GetAttributes",
                        &(),
                    )?
                    .body()
                    .deserialize()?;
                if !attrs.get("id").is_some_and(|v| v == wanted) {
                    continue;
                }
                let bits: Vec<u32> = self
                    .bus
                    .call_method(Some(app), path.as_str(), Some(ACCESSIBLE), "GetState", &())?
                    .body()
                    .deserialize()?;
                ensure!(
                    bits.first()
                        .is_some_and(|b| b & (VISIBLE | INVALID) == VISIBLE)
                        && found.is_none(),
                    "ambiguous or hidden identity indicator"
                );
                if wanted == "trust-icon-container" {
                    ensure!(
                        attrs.get("class").is_some_and(|v| v == "entry-page secure"),
                        "unverified browser security state"
                    );
                }
                found = Some(path);
            }
            node = found.ok_or_else(|| anyhow::anyhow!("no identity indicator"))?;
        }
        Ok(())
    }
    fn url(&self, app: &str, path: &OwnedObjectPath) -> Result<Zeroizing<String>> {
        let raw: String = self
            .bus
            .call_method(
                Some(app),
                path.as_str(),
                Some("org.a11y.atspi.Document"),
                "GetAttributeValue",
                &("DocURL",),
            )?
            .body()
            .deserialize()?;
        Ok(Zeroizing::new(raw))
    }
    /// On the privileged manager only, query the focused entry by state,
    /// class and role. Never read its value, label or the extension name.
    /// Firefox removes FOCUSED from the document when an entry gains it.
    fn shortcut_entry(&self, app: &str, document: &OwnedObjectPath) -> Result<OwnedObjectPath> {
        const MATCH_ALL: i32 = 1;
        const CANONICAL: u32 = 1;
        const ENTRY: usize = 79;
        let mut roles = vec![0i32; 4];
        roles[ENTRY / 32] = 1 << (ENTRY % 32);
        let rule = (
            vec![(FOCUSED | VISIBLE) as i32, 0],
            MATCH_ALL,
            HashMap::from([("tag", "input"), ("class", "shortcut-input")]),
            MATCH_ALL,
            roles,
            MATCH_ALL,
            Vec::<String>::new(),
            MATCH_ALL,
            false,
        );
        let matches: Vec<Node> = self
            .bus
            .call_method(
                Some(app),
                document.as_str(),
                Some("org.a11y.atspi.Collection"),
                "GetMatches",
                &(rule, CANONICAL, 2i32, true),
            )?
            .body()
            .deserialize()?;
        let [(owner, field)] = matches.as_slice() else {
            anyhow::bail!("select one shortcut entry")
        };
        ensure!(
            owner == app && *self.url(app, document)? == wire::ADDONS,
            "manager changed"
        );
        Ok(field.clone())
    }
    pub fn current(&self) -> Result<Document> {
        let app = self.browser()?;
        let (window, _) = self.child(&app, ROOT, FRAME)?;
        ensure!(
            *self.url(&app, &window)? == "chrome://browser/content/browser.xhtml",
            "not a Firefox browser"
        );
        let mut node = window.clone();
        for role in [PANEL, SCROLL_PANE, INTERNAL_FRAME] {
            node = self.child(&app, node.as_str(), role)?.0;
        }
        let (id, bits) = self.child(&app, node.as_str(), DOCUMENT_WEB)?;
        let raw = self.url(&app, &id)?;
        // Only Firefox's exact internal Add-ons Manager may record the
        // shortcut. It never supplies a site or a fill capability.
        let site = if raw.as_str() == wire::ADDONS {
            Site::Addons(self.shortcut_entry(&app, &id).ok())
        } else {
            self.secure_indicator(&app, &window)?;
            Site::Https(https_host(&raw)?)
        };
        Ok(Document {
            site,
            id,
            location: transport::digest(raw.as_bytes()),
            focused: bits & FOCUSED != 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_bare_canonical_https_authorities() {
        assert_eq!(
            https_host("https://pay.example/finish?secret=do-not-send#name").unwrap(),
            "pay.example"
        );
        for raw in [
            "about:certerror",
            "chrome://browser",
            "file:///tmp/form.html",
            "http://shop.example/",
            "https://user@shop.example/",
            "https://shop.example:8443/form",
            "https://shop.example:443/",
            "https://shop.example./",
            "https://shop.example@evil.example",
            "https://shop.example\\@evil.example",
            "https://SHOP.example/",
            "https://xn--test.example/",
            "https://%73hop.example/",
        ] {
            assert!(https_host(raw).is_err());
        }
    }
}
