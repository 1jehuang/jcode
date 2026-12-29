//! Portable byte adapters for the checked Form wire program. The authenticated
//! transport selects one channel. Never infer a dialect from a payload prefix.
#![forbid(unsafe_code)]

use std::io;

#[rustfmt::skip]
mod program;
pub use program::{Channel, Tag, compact, stream};

pub const HEADER_LEN: usize = 5;
pub const TURN_CAP: &str = "wire.turn.v1";
pub const TURN_HEADER: &str = "x-jcode-turn-wire";
pub const TURN_OFFER: &str = "form.v1";
pub const TURN_MIME: &str = "application/vnd.jcode.turn.v1";
pub const ATTACH_CAP: &str = "wire.attach.v1";
pub const ATTACH_MIME: &str = "application/vnd.jcode.attach.v1";
pub const HISTORY_MIME: &str = "application/vnd.jcode.history.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Sse,
    Form,
}

impl Format {
    pub fn negotiate(requested: bool, offered: bool) -> Option<Self> {
        if stream(requested, offered) {
            Some(Self::Form)
        } else {
            requested.then_some(Self::Sse)
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Self::Sse => "text/event-stream",
            Self::Form => TURN_MIME,
        }
    }

    pub fn response(content_type: &str, offered: bool) -> Option<Self> {
        let mime = content_type.split(';').next()?.trim();
        if offered && mime.eq_ignore_ascii_case(TURN_MIME) {
            Some(Self::Form)
        } else if mime.eq_ignore_ascii_case(Self::Sse.mime()) {
            Some(Self::Sse)
        } else {
            None
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Form wire frame")
}

fn validate(tag: Tag, channel: Channel, size: usize, limit: usize) -> io::Result<()> {
    let (actual, minimum, fixed) = tag.rule();
    program::accept(
        channel as usize,
        actual as usize,
        size,
        minimum,
        limit,
        fixed,
    )
    .then_some(())
    .ok_or_else(invalid)
}

pub fn encode_header(tag: Tag, len: usize) -> io::Result<[u8; HEADER_LEN]> {
    validate(tag, tag.rule().0, len, u32::MAX as usize)?;
    let [a, b, c, d] = (len as u32).to_be_bytes();
    Ok(program::header(tag as u8, a, b, c, d))
}

/// Validate before allocating or consuming any body. `limit` is the caller's
/// payload budget, not a suggestion from the peer.
pub fn decode_header(
    bytes: [u8; HEADER_LEN],
    channel: Channel,
    limit: usize,
) -> io::Result<(Tag, usize)> {
    let [code, a, b, c, d] = program::read(bytes);
    let tag = Tag::parse(code).ok_or_else(invalid)?;
    let len = u32::from_be_bytes([a, b, c, d]) as usize;
    validate(tag, channel, len, limit)?;
    Ok((tag, len))
}

pub fn append(out: &mut Vec<u8>, tag: Tag, payload: &[u8]) -> io::Result<()> {
    out.extend_from_slice(&encode_header(tag, payload.len())?);
    out.extend_from_slice(payload);
    Ok(())
}

/// A rejected or incomplete frame never advances the input cursor.
pub fn take<'a>(
    input: &mut &'a [u8],
    channel: Channel,
    limit: usize,
) -> io::Result<(Tag, &'a [u8])> {
    let (header, rest) = input.split_first_chunk().ok_or_else(invalid)?;
    let (tag, len) = decode_header(*header, channel, limit)?;
    let (body, tail) = rest.split_at_checked(len).ok_or_else(invalid)?;
    *input = tail;
    Ok((tag, body))
}

pub fn encode_attach(attached: &[u8], runtime: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(HEADER_LEN * 2 + attached.len() + runtime.len());
    append(&mut out, Tag::Attached, attached)?;
    append(&mut out, Tag::Runtime, runtime)?;
    Ok(out)
}

pub fn decode_attach(mut bytes: &[u8], limit: usize) -> io::Result<(&[u8], &[u8])> {
    if bytes.len() > limit {
        return Err(invalid());
    }
    let (first, attached) = take(&mut bytes, Channel::Attach, limit)?;
    let (second, runtime) = take(&mut bytes, Channel::Attach, limit)?;
    program::pair(
        first == Tag::Attached,
        second == Tag::Runtime,
        bytes.is_empty(),
    )
    .then_some((attached, runtime))
    .ok_or_else(invalid)
}

/// Unescaped UTF-8, not a line protocol. Only the first NUL delimits status.
pub fn end(status: &str, body: &str) -> io::Result<Vec<u8>> {
    if status.contains('\0') || body.is_empty() {
        return Err(invalid());
    }
    let len = status.len() + 1 + body.len();
    let mut bytes = Vec::with_capacity(HEADER_LEN + len);
    bytes.extend_from_slice(&encode_header(Tag::End, len)?);
    bytes.extend_from_slice(status.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(body.as_bytes());
    Ok(bytes)
}

/// Both consumers still apply their own outcome/receipt validation. In
/// particular a Progress payload must not be able to masquerade as End.
#[derive(Debug, Eq, PartialEq)]
pub enum Turn<'a> {
    Heartbeat,
    Text { text: &'a str, legacy: bool },
    Plain(&'a str),
    Reasoning(&'a str),
    Progress(&'a [u8]),
    End { status: &'a str, body: &'a str },
}

pub fn turn(tag: Tag, payload: &[u8]) -> io::Result<Turn<'_>> {
    validate(tag, Channel::Turn, payload.len(), u32::MAX as usize)?;
    let utf8 = || std::str::from_utf8(payload).map_err(|_| invalid());
    Ok(match tag {
        Tag::Heartbeat => Turn::Heartbeat,
        Tag::Text | Tag::TextEvent => Turn::Text {
            text: utf8()?,
            legacy: tag == Tag::Text,
        },
        Tag::Plain => Turn::Plain(utf8()?),
        Tag::Reasoning => Turn::Reasoning(utf8()?),
        Tag::Progress => Turn::Progress(payload),
        Tag::End => {
            let (status, body) = utf8()?.split_once('\0').ok_or_else(invalid)?;
            if !status.is_ascii() || status.len() < 3 || body.is_empty() {
                return Err(invalid());
            }
            Turn::End { status, body }
        }
        _ => return Err(invalid()),
    })
}

#[cfg(test)]
mod tests;
