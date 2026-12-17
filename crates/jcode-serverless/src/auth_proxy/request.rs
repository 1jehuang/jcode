//! The proxy buffers one fixed-length request and always closes the connection.
use super::{GRANT_HEADER, PROVIDER_HEADER};
use reqwest::header::{HeaderName, HeaderValue};

#[derive(Default)]
pub(super) struct Headers {
    pub grant: Option<String>,
    pub provider: Option<String>,
    pub length: Option<usize>,
    pub forward: String,
}

impl Headers {
    pub fn push(&mut self, line: &str) -> Result<(), (&'static str, &'static str)> {
        const INVALID: (&str, &str) = ("400 Bad Request", "invalid request header");
        let (key, value) = line
            .strip_suffix("\r\n")
            .and_then(|s| s.split_once(':'))
            .ok_or(INVALID)?;
        let name = HeaderName::from_bytes(key.as_bytes()).map_err(|_| INVALID)?;
        let value = value.trim_matches([' ', '\t']);
        HeaderValue::from_bytes(value.as_bytes()).map_err(|_| INVALID)?;
        match name.as_str() {
            GRANT_HEADER | PROVIDER_HEADER => {
                let field = if name == GRANT_HEADER {
                    &mut self.grant
                } else {
                    &mut self.provider
                };
                if field.replace(value.to_owned()).is_some() {
                    return Err(("403 Forbidden", "ambiguous grant or provider"));
                }
            }
            "transfer-encoding" => {
                return Err(("400 Bad Request", "unsupported transfer encoding"));
            }
            "expect" => return Err(("417 Expectation Failed", "unsupported expectation")),
            "content-length" => {
                let length = value
                    .parse::<usize>()
                    .ok()
                    .filter(|_| value.bytes().all(|b| b.is_ascii_digit()))
                    .ok_or(("400 Bad Request", "invalid content length"))?;
                if self.length.is_some_and(|old| old != length) {
                    return Err(("400 Bad Request", "conflicting content lengths"));
                }
                if length > crate::gateway::MAX_BODY_BYTES {
                    return Err(("413 Payload Too Large", "request body too large"));
                }
                self.length = Some(length);
            }
            // Rebuild framing and authorization from the buffered body and vault only.
            "authorization"
            | "connection"
            | "proxy-authorization"
            | "proxy-connection"
            | "keep-alive"
            | "te"
            | "trailer"
            | "upgrade" => {}
            _ => self.forward.push_str(line),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_unambiguous_fixed_length_is_accepted() {
        for invalid in ["", "two", "+2", "-2", "2, 2", "18446744073709551616"] {
            let mut headers = Headers::default();
            let line = format!("Content-Length: {invalid}\r\n");
            assert_eq!(headers.push(&line).unwrap_err().0, "400 Bad Request");
        }
        let mut headers = Headers::default();
        headers.push("Content-Length: 2\r\n").unwrap();
        headers.push("content-length: 2\r\n").unwrap();
        assert_eq!(headers.length, Some(2));
        assert!(headers.forward.is_empty());
        assert_eq!(
            headers.push("Content-Length: 0\r\n").unwrap_err().0,
            "400 Bad Request"
        );
        let too_big = format!("Content-Length: {}\r\n", crate::gateway::MAX_BODY_BYTES + 1);
        assert_eq!(
            Headers::default().push(&too_big).unwrap_err().0,
            "413 Payload Too Large"
        );
    }

    #[test]
    fn transfer_encoding_is_unsupported_with_or_without_a_length() {
        for length in [None, Some(0)] {
            let mut headers = Headers {
                length,
                ..Default::default()
            };
            assert_eq!(
                headers
                    .push("Transfer-Encoding: chunked\r\n")
                    .unwrap_err()
                    .0,
                "400 Bad Request"
            );
            assert!(headers.forward.is_empty());
        }
    }

    #[test]
    fn only_valid_end_to_end_headers_are_forwarded() {
        let mut headers = Headers::default();
        for line in [
            "Authorization: ignored",
            "Connection: close",
            "Content-Type: application/json",
        ] {
            headers.push(&format!("{line}\r\n")).unwrap();
        }
        assert_eq!(headers.forward, "Content-Type: application/json\r\n");
        for invalid in [
            "",
            "invalid\r\n",
            " Content-Length: 2\r\n",
            "Host: localhost\r",
        ] {
            assert!(headers.push(invalid).is_err());
        }
    }
}
