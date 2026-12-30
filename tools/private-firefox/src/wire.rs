//! Only the paired native client speaks this protocol. There is intentionally no
//! request for page source, scripts, arbitrary chords, clipboard or file access.
use anyhow::{Result, bail, ensure};
use std::{
    io::{Read, Write},
    net::Ipv4Addr,
};
use zeroize::Zeroizing;

pub const WIDTH: u16 = 800;
pub const HEIGHT: u16 = 1040;
pub const ADDONS: &str = "about:addons";
const MAX_CLIENT_PACKET: usize = 256;
const MAX_SERVER_PACKET: usize = 2 * 1024 * 1024;

pub fn local(ip: Ipv4Addr) -> bool {
    ip.is_private() || matches!(ip.octets(), [100, 64..=127, _, _])
}

/// A site suggestion carries only a hostname. Item suggestions use a separate
/// catalog grammar. Neither can specify a phone endpoint or a checkout URL.
pub fn valid_host(name: &str) -> bool {
    name.len() <= 120
        && name
            .rsplit_once('.')
            .is_some_and(|(_, tld)| tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_lowercase()))
        && name.split('.').all(|part| {
            (1..=63).contains(&part.len())
                && !part.starts_with('-')
                && !part.ends_with('-')
                && !part.starts_with("xn--")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

pub fn read_packet(stream: &mut impl Read) -> Result<Zeroizing<Vec<u8>>> {
    let mut header = [0; 4];
    stream.read_exact(&mut header)?;
    let len = u32::from_be_bytes(header) as usize;
    ensure!(
        (1..=MAX_CLIENT_PACKET).contains(&len),
        "invalid packet length"
    );
    let mut data = Zeroizing::new(vec![0; len]);
    stream.read_exact(&mut data)?;
    Ok(data)
}

pub fn write_packet(stream: &mut impl Write, data: &[u8]) -> Result<()> {
    ensure!(
        (1..=MAX_SERVER_PACKET).contains(&data.len()),
        "invalid response length"
    );
    stream.write_all(&(data.len() as u32).to_be_bytes())?;
    stream.write_all(data)?;
    stream.flush()?;
    Ok(())
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Input<'a> {
    Tap(u16, u16),
    Scroll(u16, u16, i8),
    Text(&'a str),
    Key(u8),
    Vault,
    Card,
    AssignCard,
    Identity,
    AssignIdentity,
}

pub enum Request<'a> {
    Frame,
    Close,
    Open(&'a str),
    IdentityStart(Option<&'a str>),
    Listing(crate::product::Product<'a>),
    OnFrame(u32, Input<'a>),
}

pub fn request(packet: &[u8]) -> Result<Request<'_>> {
    let (&kind, rest) = packet
        .split_first()
        .ok_or_else(|| anyhow::anyhow!("empty packet"))?;
    match packet {
        b"F" => return Ok(Request::Frame),
        b"Q" => return Ok(Request::IdentityStart(None)),
        b"X" => return Ok(Request::Close),
        _ => {}
    }
    let Some((seq, args)) = rest.split_first_chunk::<4>() else {
        bail!("missing sequence")
    };
    let input = match (kind, args) {
        (b'T', [a, b, c, d]) | (b'W', [a, b, c, d, _]) => {
            let x = u16::from_be_bytes([*a, *b]);
            let y = u16::from_be_bytes([*c, *d]);
            ensure!(x < WIDTH && y < HEIGHT, "outside viewport");
            if kind == b'T' {
                Input::Tap(x, y)
            } else {
                let steps = args[4] as i8;
                ensure!((1..=8).contains(&steps.unsigned_abs()), "invalid scroll");
                Input::Scroll(x, y, steps)
            }
        }
        (b'I', text)
            if (1..=128).contains(&text.len()) && text.iter().all(|b| (32..=126).contains(b)) =>
        {
            Input::Text(std::str::from_utf8(text)?)
        }
        (b'K', [key @ 1..=7]) => Input::Key(*key),
        (b'L', bytes) if *seq == [0; 4] => {
            let item = crate::product::Product::parse(std::str::from_utf8(bytes)?)
                .ok_or_else(|| anyhow::anyhow!("invalid item suggestion"))?;
            return Ok(Request::Listing(item));
        }
        (b'N' | b'H', bytes) => {
            let host = std::str::from_utf8(bytes)?;
            ensure!(valid_host(host), "invalid host");
            ensure!(*seq == [0; 4], "navigation only allowed at startup");
            return Ok(if kind == b'H' {
                Request::IdentityStart(Some(host))
            } else {
                Request::Open(host)
            });
        }
        (b'V', []) => Input::Vault,
        (b'C', []) => Input::Card,
        (b'D', []) => Input::Identity,
        (b'A', []) => Input::AssignIdentity,
        (b'B', []) => Input::AssignCard,
        _ => bail!("unsupported request"),
    };
    Ok(Request::OnFrame(u32::from_be_bytes(*seq), input))
}

#[repr(u8)]
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Status {
    Ready = 0,
    Stale,
    Unavailable,
    Sent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Off,
    Page { card: bool, identity: bool },
    Setup { card: bool, identity: bool },
}

pub fn frame(
    seq: u32,
    status: Status,
    vault: bool,
    shortcut: Shortcut,
    host: Option<&str>,
    jpeg: &[u8],
) -> Result<Zeroizing<Vec<u8>>> {
    ensure!(
        host.is_none_or(valid_host) && (!vault || host.is_some()),
        "invalid capabilities"
    );
    let flags = vault as u8
        | match shortcut {
            Shortcut::Off => 0,
            Shortcut::Page { card, identity } => {
                ensure!(host.is_some(), "missing page host");
                (2 * card as u8) | (8 * identity as u8)
            }
            Shortcut::Setup { card, identity } => {
                ensure!(host.is_none(), "setup on page");
                (4 * card as u8) | (16 * identity as u8)
            }
        };
    let host = host.unwrap_or_default();
    let mut bytes = Zeroizing::new(Vec::with_capacity(8 + host.len() + jpeg.len()));
    bytes.push(b'J');
    bytes.extend(seq.to_be_bytes());
    bytes.extend([status as u8, flags, host.len() as u8]);
    bytes.extend_from_slice(host.as_bytes());
    bytes.extend_from_slice(jpeg);
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_a_distinct_startup_only_command() {
        let name = b"item/v1/homedepot/329867052/1";
        let mut packet = [b"L\0\0\0\0".as_slice(), name].concat();
        assert!(matches!(request(&packet), Ok(Request::Listing(_))));
        packet[4] = 1;
        assert!(request(&packet).is_err());
        for prefix in *b"NH" {
            assert!(request(&[&[prefix, 0, 0, 0, 0][..], name].concat()).is_err());
        }
        for bad in [
            "www.homedepot.com",
            "item/v1/homedepot/329867052/1?checkout",
            "item/v1/shop.example/1234/1",
        ] {
            assert!(request(&[b"L\0\0\0\0".as_slice(), bad.as_bytes()].concat()).is_err());
        }
    }

    #[test]
    fn only_private_interfaces() {
        for ip in [
            "10.0.0.1",
            "172.16.0.2",
            "192.168.0.3",
            "100.64.0.1",
            "100.127.255.254",
        ] {
            assert!(local(ip.parse().unwrap()));
        }
        for ip in [
            "127.0.0.1",
            "0.0.0.0",
            "1.2.3.4",
            "172.32.0.1",
            "100.63.255.255",
            "100.128.0.0",
            "169.254.1.2",
        ] {
            assert!(!local(ip.parse().unwrap()));
        }
    }

    #[test]
    fn no_routing_or_authority_in_hints() {
        assert!(valid_host("checkout-1.shop.example"));
        for host in [
            "",
            "SHOP.example",
            "user@shop.example",
            "shop.example:443",
            "shop.example.",
            "shop..example",
            "127.0.0.1",
            "https://shop.example",
            "a.b",
            "xn--x.example",
            "shop.example?x",
            "a-.example",
            "a.\nexample",
            "á.example",
            "a.example/",
            "a.example#frag",
            &format!("{}.test", "a".repeat(64)),
            &format!("{}{}.test", "b.".repeat(50), "a".repeat(20)),
        ] {
            assert!(!valid_host(host));
        }
    }

    #[test]
    fn bounded_frames_and_input_grammar() {
        for raw in [
            &b""[..],
            b"\0\0\0\0",
            b"\0\0\x01\x01",
            b"\0\0\0\x02X",
            b"\xff\xff\xff\xff",
        ] {
            assert!(read_packet(&mut &raw[..]).is_err());
        }
        for cmd in [
            &b""[..],
            b"F\0",
            b"X\0",
            b"V1234x",
            b"C1234x",
            b"B1234x",
            b"T1234\x03\x20\0\0",
            b"T1234\0\0\x04\x10",
            b"K1234\0",
            b"K1234\x08",
            b"W1234\0\0\0\0\x80",
            b"W1234\0\0\0\0\0",
            b"I1234\n",
            b"I1234",
            b"N1234evil.com/path",
            b"D1234x",
            b"A1234x",
            b"Q1234",
            b"H1234pay.example",
            b"H\0\0\0\0pay.example/path",
            &[b'I'; 134],
        ] {
            assert!(request(cmd).is_err());
        }
        assert!(matches!(
            request(b"T\0\0\x01\x02\x03\x1f\x04\x0f"),
            Ok(Request::OnFrame(258, Input::Tap(799, 1039)))
        ));
        assert!(matches!(
            request(b"W\0\0\0\x01\0\x03\0\x04\xf8"),
            Ok(Request::OnFrame(1, Input::Scroll(3, 4, -8)))
        ));
        assert!(matches!(
            request(b"N\0\0\0\0shop.example"),
            Ok(Request::Open("shop.example"))
        ));
        assert!(matches!(request(b"Q"), Ok(Request::IdentityStart(None))));
        assert!(matches!(
            request(b"H\0\0\0\0shop.example"),
            Ok(Request::IdentityStart(Some("shop.example")))
        ));
        for (kind, expected) in [
            (b'B', Input::AssignCard),
            (b'A', Input::AssignIdentity),
            (b'D', Input::Identity),
            (b'C', Input::Card),
        ] {
            assert!(
                matches!(request(&[kind,0,0,0,4]), Ok(Request::OnFrame(4, actual)) if actual == expected)
            );
        }
        let host = Some("a.example");
        for (card, identity, page_flags, setup_flags) in [
            (true, false, 3, 4),
            (false, true, 9, 16),
            (true, true, 11, 20),
        ] {
            let page = Shortcut::Page { card, identity };
            let setup = Shortcut::Setup { card, identity };
            let encode =
                |vault, shortcut, host| frame(1, Status::Ready, vault, shortcut, host, b"jpeg");
            assert!(encode(false, page, None).is_err());
            assert!(encode(false, setup, host).is_err());
            assert!(encode(true, setup, None).is_err());
            assert_eq!(encode(true, page, host).unwrap()[6], page_flags);
            let packet = encode(false, setup, None).unwrap();
            assert_eq!(packet[6], setup_flags);
            assert_eq!(&packet[7..], b"\0jpeg");
        }
        assert!(frame(1, Status::Ready, true, Shortcut::Off, None, b"jpeg").is_err());
        let data = frame(
            256,
            Status::Stale,
            true,
            Shortcut::Off,
            Some("a.example"),
            b"jpeg",
        )
        .unwrap();
        assert_eq!(&*data, b"J\0\0\x01\0\x01\x01\x09a.examplejpeg");
    }
}
