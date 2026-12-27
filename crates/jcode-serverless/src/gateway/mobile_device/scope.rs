//! Pure scope checks shared by the gateway and the device worker.
use crate::isolation::{valid_component, valid_remote};

pub(super) fn valid_mobile_id(id: &str) -> bool {
    id.strip_prefix("session_exec-")
        .is_some_and(|suffix| !suffix.is_empty())
        && valid_component(id.as_bytes())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceScope {
    Chat(String),
    AllMobile,
    Owner,
}

impl DeviceScope {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "*" => Some(Self::AllMobile),
            "@owner-v1" => Some(Self::Owner),
            id if valid_mobile_id(id) => Some(Self::Chat(id.to_owned())),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Chat(id) if valid_mobile_id(id) => id,
            // Even a manually constructed Chat must not encode as a broader scope.
            Self::Chat(_) => "",
            Self::AllMobile => "*",
            Self::Owner => "@owner-v1",
        }
    }

    fn permits_mobile(&self, id: &str) -> bool {
        valid_mobile_id(id)
            && match self {
                Self::Chat(bound) => bound == id,
                Self::AllMobile | Self::Owner => true,
            }
    }

    /// The gateway supplies verified identities and provenance. A continuation
    /// is not a direct mobile turn, even if its ID looks like a chat ID.
    pub fn permits_turn(
        &self,
        owner: &str,
        tenant: &str,
        session_id: &str,
        direct_mobile: bool,
    ) -> bool {
        if owner != tenant || !valid_remote(owner.as_bytes()) {
            return false;
        }
        if direct_mobile {
            self.permits_mobile(session_id)
        } else {
            matches!(self, Self::Owner) && valid_component(session_id.as_bytes())
        }
    }

    /// Check the entire worker key before dispatch. The leading `::` after
    /// the configured owner is mandatory, so a prefix is never a match.
    pub fn permits_frame(&self, owner: &str, session: &str) -> bool {
        if !valid_remote(owner.as_bytes()) {
            return false;
        }
        let Some(route) = session.strip_prefix(owner) else {
            return false;
        };
        match self {
            Self::Owner => route.strip_prefix("::owner::").is_some_and(|id| {
                // A continued phone turn may have a native session ID.
                valid_component(id.strip_prefix("mobile::").unwrap_or(id).as_bytes())
            }),
            Self::Chat(_) | Self::AllMobile => route
                .strip_prefix("::mobile::")
                .is_some_and(|id| self.permits_mobile(id)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::DeviceScope::{self, AllMobile, Chat, Owner};

    const CHAT: &str = "session_exec-a";

    #[test]
    fn only_explicit_scopes_round_trip() {
        for (value, scope) in [
            (CHAT, Chat(CHAT.into())),
            ("*", AllMobile),
            ("@owner-v1", Owner),
        ] {
            assert_eq!(scope.as_str(), value);
            assert_eq!(DeviceScope::parse(value), Some(scope));
        }
        for token in ["*", "@owner-v1"] {
            assert!(DeviceScope::parse(Chat(token.into()).as_str()).is_none());
        }
        for bad in [
            "",
            " *",
            "**",
            "owner",
            "@owner",
            "@OWNER-v1",
            "@owner-v2",
            "@owner-v1 ",
            "session_exec-",
            "session_exec-ä",
            "session_exec-a::b",
            "native",
        ] {
            assert_eq!(DeviceScope::parse(bad), None, "{bad:?}");
            assert!(!Chat(bad.into()).permits_turn("a", "a", bad, true));
        }
    }

    #[test]
    fn turns_and_frames_require_exact_owner_and_explicit_scope() {
        for (scope, owner_scope, other_chat) in [
            (Chat(CHAT.into()), false, false),
            (AllMobile, false, true),
            (Owner, true, true),
        ] {
            for tenant in ["a", "aa", "A", "b", "local"] {
                let same = tenant == "a";
                for (id, direct) in [
                    (CHAT, true),
                    ("session_exec-aa", other_chat),
                    ("native", false),
                ] {
                    assert_eq!(scope.permits_turn("a", tenant, id, true), same && direct);
                    assert_eq!(
                        scope.permits_turn("a", tenant, id, false),
                        same && owner_scope
                    );
                    for (path, allowed) in [
                        ("", false),
                        ("mobile::", !owner_scope && direct),
                        ("owner::", owner_scope),
                        ("owner::mobile::", owner_scope),
                    ] {
                        let frame = format!("{tenant}::{path}{id}");
                        assert_eq!(scope.permits_frame("a", &frame), same && allowed, "{frame}");
                    }
                }
            }
            for bad in ["", "local", "a::owner", "ä", "../other"] {
                assert!(!scope.permits_turn(bad, bad, CHAT, true));
                assert!(!scope.permits_turn(bad, bad, CHAT, false));
                assert!(!scope.permits_frame(bad, &format!("{bad}::mobile::{CHAT}")));
                assert!(!scope.permits_frame(bad, &format!("{bad}::owner::{CHAT}")));
            }
            for malformed in [
                "a",
                "a::mobile::*",
                "a::owner::",
                "a::owner::mobile::",
                "a::owner::../b",
                "a::mobile::session_exec-a::b",
                "a::owner::owner::a",
                "a::owner::mobile::a::b",
                "a::owner::ä",
                "a::owner:::b",
                "a:owner::b",
                "a::OWNER::b",
            ] {
                assert!(!scope.permits_frame("a", malformed), "{malformed}");
            }
        }
    }

    #[test]
    fn every_ascii_byte_is_checked_in_each_component() {
        for byte in 0..=127u8 {
            let allowed = matches!(byte, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-');
            let id = char::from(byte).to_string();
            let chat = format!("session_exec-{id}");
            assert_eq!(DeviceScope::parse(&chat).is_some(), allowed);
            assert_eq!(Owner.permits_turn(&id, &id, "x", false), allowed);
            assert_eq!(Owner.permits_turn("a", "a", &id, false), allowed);
            assert_eq!(
                Owner.permits_frame("a", &format!("a::owner::{id}")),
                allowed
            );
            assert_eq!(
                AllMobile.permits_frame("a", &format!("a::mobile::{chat}")),
                allowed
            );
        }
    }

    #[test]
    fn tenant_and_session_length_limits_are_independent() {
        let component = "a".repeat(129);
        let mobile = format!("session_exec-{component}");
        for n in 0..=129 {
            let (id, chat) = (&component[..n], &mobile[..n]);
            let is_chat = n > "session_exec-".len() && n <= 128;
            assert_eq!(DeviceScope::parse(chat).is_some(), is_chat);
            for m in 0..=129 {
                let owner = &component[..m];
                let valid_owner = (1..=128).contains(&m);
                let valid = valid_owner && (1..=128).contains(&n);
                assert_eq!(Owner.permits_turn(owner, owner, id, false), valid);
                assert_eq!(
                    Owner.permits_frame(owner, &format!("{owner}::owner::mobile::{id}")),
                    valid
                );
                assert_eq!(
                    Owner.permits_turn(owner, owner, chat, true),
                    valid_owner && is_chat
                );
                assert_eq!(
                    AllMobile.permits_frame(owner, &format!("{owner}::mobile::{chat}")),
                    valid_owner && is_chat
                );
            }
        }
    }
}
