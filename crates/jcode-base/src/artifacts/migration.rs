//! Purpose: Snapshot legacy panel and applet content while retaining local compatibility identities.
//! Invariants: Original sources remain intact and linked panel materialization requires explicit admission.
//! Outbound module/file tree:
//! crates/jcode-base/src/artifacts/migration.rs
//! ├── crates/jcode-applet-types/src/lib.rs
//! ├── crates/jcode-base/src/artifacts/blobs.rs
//! ├── crates/jcode-base/src/artifacts/mod.rs
//! ├── crates/jcode-base/src/artifacts/schema.rs
//! ├── crates/jcode-side-panel-types/src/lib.rs
//! ├── external: anyhow [runtime]
//! ├── external: serde_json [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/artifacts/migration.rs
//! └── crates/jcode-base/src/artifacts/mod.rs
use super::{LocalPrincipal, Repository, blobs, schema::*};
use anyhow::{Result, bail};
use jcode_side_panel_types::{PersistedSidePanelPage, SidePanelPageFormat, SidePanelPageSource};
use std::{collections::BTreeMap, path::Path};

/// Trusted caller explicitly chooses linked-file materialization. False rejects
/// linked sources rather than silently exporting ambient filesystem content.
pub fn panel(
    repo: &Repository,
    principal: &LocalPrincipal,
    session: &str,
    page: &PersistedSidePanelPage,
    include_linked: bool,
) -> Result<Receipt> {
    valid_id(session)?;
    if page.source == SidePanelPageSource::Ephemeral {
        bail!("ephemeral panels cannot be imported");
    }
    if page.source == SidePanelPageSource::LinkedFile && !include_linked {
        bail!("linked source requires explicit materialization consent");
    }
    let bytes = blobs::read(Path::new(&page.file_path), MAX_BLOB_BYTES as u64)?;
    let (kind, mime) = match page.format {
        SidePanelPageFormat::Markdown => {
            std::str::from_utf8(&bytes)?;
            (Kind::Markdown, "text/markdown")
        }
        SidePanelPageFormat::Pdf => {
            if !bytes.starts_with(b"%PDF-") {
                bail!("invalid PDF signature");
            }
            (Kind::Pdf, "application/pdf")
        }
    };
    let identity = format!("side-panel://{session}/{}", page.id);
    import(repo, principal, &identity, &page.title, kind, &bytes, mime)
}
pub fn applet(
    repo: &Repository,
    principal: &LocalPrincipal,
    session: &str,
    instance: &jcode_applet_types::Instance,
) -> Result<Receipt> {
    valid_id(session)?;
    jcode_applet_types::validate_document(
        &instance.document,
        &jcode_applet_types::agent::manifest(),
        &jcode_applet_types::Limits::default(),
    )
    .map_err(|e| anyhow::anyhow!("invalid applet: {e}"))?;
    let bytes = serde_json::to_vec(instance)?;
    let identity = format!("applet://{session}/{}", instance.id);
    import(
        repo,
        principal,
        &identity,
        &instance.document.title,
        Kind::Applet,
        &bytes,
        "application/vnd.jcode.applet+json",
    )
}
fn import(
    repo: &Repository,
    principal: &LocalPrincipal,
    identity: &str,
    title: &str,
    kind: Kind,
    bytes: &[u8],
    mime: &str,
) -> Result<Receipt> {
    let content = repo.put_blob(principal, bytes, mime)?;
    let artifact = format!(
        "legacy_{}",
        digest(format!("{}:{identity}", principal.id()).as_bytes())
    );
    let operation_id = format!(
        "import_{}",
        digest(&serde_json::to_vec(&(identity, title, &content))?)
    );
    // Import is a snapshot, never an implicit overwrite of an edited artifact.
    repo.mutate(
        principal,
        Mutation {
            artifact,
            expected: None,
            operation_id,
            title: title.into(),
            kind,
            content,
            assets: BTreeMap::new(),
            legacy_identity: Some(identity.into()),
        },
    )
}
