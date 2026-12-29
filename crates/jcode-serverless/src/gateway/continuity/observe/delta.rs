//! Stateless encoding of an already authorized active display. No checkpoint,
//! command, or peer request uses the offered bytes or treats them as evidence.
use super::{Deserialize, Digest, Sha256, Viewer};
use jcode_form_wire::{Tag, append};
use serde_json::value::RawValue;

#[cfg(test)]
mod tests;

const MAX_JSON: usize = 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) struct Offer {
    len: usize,
    digest: [u8; 32],
}

impl Offer {
    pub(super) fn parse(value: &str) -> Option<Self> {
        let (len, digest) = value.strip_prefix("v1:")?.split_once(':')?;
        let mut offer = Self {
            len: len.parse().ok()?,
            digest: [0; 32],
        };
        hex::decode_to_slice(digest, &mut offer.digest).ok()?;
        ((2048..=512 * 1024).contains(&offer.len) && offer.header() == value).then_some(offer)
    }

    pub(super) fn header(&self) -> String {
        format!("v1:{}:{}", self.len, hex::encode(self.digest))
    }
}

pub(super) struct Body {
    pub(super) bytes: Vec<u8>,
    pub(super) prefix: Option<Offer>,
}

#[derive(Deserialize)]
struct Active<'a> {
    tenant_id: &'a str,
    session_id: &'a str,
    revision: Option<&'a str>,
    active_turn_id: &'a str,
    cursor: &'a str,
    #[serde(borrow)]
    history: &'a RawValue,
}

pub(super) fn encode(bytes: Vec<u8>, viewer: &Viewer) -> Body {
    if viewer.mobile
        && !viewer.local_only
        && bytes.len() <= MAX_JSON
        && let (Some(base), Some(known)) = (viewer.prefix, viewer.known.as_deref())
        && let Some(frame) = suffix(&bytes, known, base)
    {
        return Body {
            bytes: frame,
            prefix: Some(base),
        };
    }
    Body {
        bytes,
        prefix: None,
    }
}

fn suffix(body: &[u8], known: &str, base: Offer) -> Option<Vec<u8>> {
    // Only a changed active snapshot contains all these fields. The cursor
    // still decides whether to project history at all, before encoding.
    let view: Active = serde_json::from_slice(body).ok()?;
    let history = view.history.get().as_bytes();
    if known == view.cursor || base.len >= history.len() {
        return None;
    }
    let mut hash = Sha256::new();
    for part in [
        view.tenant_id,
        view.session_id,
        view.revision.unwrap_or_default(),
        view.active_turn_id,
        known,
    ] {
        hash.update(part);
        hash.update([0]);
    }
    hash.update(&history[..base.len]);
    if hash.finalize()[..] != base.digest {
        return None;
    }
    // RawValue borrows the exact field from body. Preserve every other byte,
    // including credentials-free display metadata on either side of the field.
    let start = history.as_ptr() as usize - body.as_ptr() as usize;
    let mut frame = Vec::with_capacity(body.len() - base.len + 2 * jcode_form_wire::HEADER_LEN);
    append(&mut frame, Tag::Head, &body[..start]).ok()?;
    append(&mut frame, Tag::Suffix, &body[start + base.len..]).ok()?;
    (frame.len() + 256 < body.len()).then_some(frame)
}
