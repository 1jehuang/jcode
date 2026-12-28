//! Display provenance shared by the daemon, its history bridge, sync and SDK.
//! Never change the role used by an inference provider. For old records only,
//! recognize the *envelopes* the runtime wrote before it carried provenance.
use crate::StoredDisplayRole;

impl StoredDisplayRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::BackgroundTask => "background_task",
            Self::FileActivity => "file_activity",
            Self::JarvisUser => "jarvis_user",
        }
    }
}

/// An unknown or newly added notification must not confirm queued human input.
pub fn is_human(role: &str) -> bool {
    matches!(role, "user" | "jarvis_user")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Completion<'a> {
    pub sender: &'a str,
    pub outcome: Option<&'static str>,
    pub details: &'a str,
}

/// The gateway sends only `Final response`, while local workers may supply a
/// lane plan, captured output, or an explicit absence report. A sender's lane
/// label can contain spaces. A one-line example in ordinary prose is not a wake.
pub fn completion(text: &str) -> Option<Completion<'_>> {
    let (intro, details) = text.strip_prefix("Agent ")?.split_once("\n\n")?;
    if intro.contains(['\r', '\n'])
        || !(details.starts_with("Final response:\n")
            || details.starts_with("Lane plan:\n")
            || details.starts_with("Recent output (automatically captured):\n")
            || details.starts_with("No recent assistant output was captured. "))
    {
        return None;
    }
    [
        (" finished their work and is ready for more.", None),
        (" completed their work.", None),
        (" finished with status failed.", Some("failed")),
        (" stopped.", Some("stopped")),
        (" crashed while working.", Some("crashed")),
    ]
    .into_iter()
    .find_map(|(suffix, outcome)| {
        let sender = intro.strip_suffix(suffix)?.trim();
        (!sender.is_empty()).then_some(Completion {
            sender,
            outcome,
            details,
        })
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery<'a> {
    Direct {
        sender: &'a str,
        body: &'a str,
    },
    Broadcast {
        sender: &'a str,
        body: &'a str,
    },
    Channel {
        channel: &'a str,
        sender: &'a str,
        body: &'a str,
    },
    Report(Completion<'a>),
    Collapsible {
        expanded: bool,
        summary: &'a str,
        body: &'a str,
    },
    Await,
    Background,
    FileActivity,
    Restored,
    Scheduled,
}

fn name(s: &str) -> bool {
    !s.is_empty() && !s.contains(char::is_whitespace)
}

/// A gateway wait receipt includes a hyphenated UUID, not just the words
/// "Swarm wait". Don't classify tool registration replies or pasted prose.
pub fn hosted_swarm_wait_outcome(text: &str) -> Option<&str> {
    let (id, outcome) = text
        .trim_start()
        .strip_prefix("Swarm wait ")?
        .split_once(' ')?;
    if id.len() != 36
        || !id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
    {
        return None;
    }
    match outcome.trim_end() {
        result @ ("satisfied"
        | "timed out"
        | "interrupted by gateway restart. Check worker status.") => Some(result),
        _ => None,
    }
}

pub fn delivery(text: &str) -> Option<Delivery<'_>> {
    use Delivery::*;
    // A quoted, indented or fenced example must remain user input. The old
    // await formatter alone prepended whitespace to the generated header.
    if text.trim_start().starts_with("🐝 **Swarm await finished**")
        || hosted_swarm_wait_outcome(text).is_some()
    {
        return Some(Await);
    }
    if let Some(rest) = text.strip_prefix("\u{200b}\u{200b}swarm-tldr:") {
        let (mode, rest) = rest.split_once("\u{200b}\u{200b}")?;
        let expanded = match mode {
            "collapsed" => false,
            "expanded" => true,
            _ => return None,
        };
        let (summary, body) = rest.split_once('\n').unwrap_or((rest, ""));
        return Some(Collapsible {
            expanded,
            summary,
            body,
        });
    }
    if text.starts_with("Agent ") {
        return completion(text).map(Report);
    }
    if let Some(rest) = text.strip_prefix("DM from ") {
        let (sender, body) = rest.split_once(": ")?;
        return name(sender).then_some(Direct { sender, body });
    }
    if let Some(rest) = text.strip_prefix("Cross-swarm DM from ") {
        let (sender, body) = rest.split_once(": ")?;
        return (!sender.trim().is_empty() && !sender.contains(['\r', '\n']))
            .then_some(Direct { sender, body });
    }
    if let Some(rest) = text.strip_prefix("broadcast from ") {
        let (sender, body) = rest.split_once(": ")?;
        return name(sender).then_some(Broadcast { sender, body });
    }
    if let Some(rest) = text.strip_prefix('#') {
        let (head, body) = rest.split_once(": ")?;
        let (channel, sender) = head.split_once(" from ")?;
        return (name(channel) && name(sender)).then_some(Channel {
            channel,
            sender,
            body,
        });
    }
    if text.starts_with("⚠ File activity: ") || text.starts_with("⚠️ File activity: ") {
        return Some(FileActivity);
    }
    if text.starts_with("**Background task") {
        let first = text.lines().next()?;
        for prefix in [
            "**Background task** `",
            "**Background task progress** `",
            "**Background task stalled** `",
            "**Background task started** `",
        ] {
            if let Some(rest) = first.strip_prefix(prefix) {
                let (id, tail) = rest.split_once("` · `")?;
                let (tool, _) = tail.split_once('`')?;
                return (!id.is_empty() && !tool.is_empty()).then_some(Background);
            }
        }
    }
    if text.starts_with(
        "[auto] Your session was interrupted by a server reload while a tool was running.",
    ) {
        return Some(Restored);
    }
    if text.trim_start().starts_with("[Scheduled task]\n") {
        return Some(Scheduled);
    }
    None
}

pub fn legacy_display_role(text: &str) -> Option<StoredDisplayRole> {
    use Delivery::*;
    Some(match delivery(text)? {
        Await | Background => StoredDisplayRole::BackgroundTask,
        FileActivity => StoredDisplayRole::FileActivity,
        _ => StoredDisplayRole::System,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelopes_and_plain_prose_are_distinct() {
        for body in [
            "Final response:\nWorks",
            "Lane plan:\na",
            "Recent output (automatically captured):\nOK",
            "No recent assistant output was captured. Check worker.",
        ] {
            let text = format!("Agent build tests completed their work.\n\n{body}");
            assert_eq!(completion(&text).unwrap().sender, "build tests");
            assert_eq!(legacy_display_role(&text), Some(StoredDisplayRole::System));
        }
        for text in [
            "DM from fox: ok",
            "#jobs from fox: ready",
            "Cross-swarm DM from fox (swarm 'a'): ready",
            "broadcast from owl: hello",
            "**Background task progress** `one` · `build`\n\nStarted",
            "🐝 **Swarm await finished**",
            "Swarm wait 12345678-1234-1234-1234-123456789abc satisfied",
        ] {
            assert!(legacy_display_role(text).is_some(), "{text}");
        }
        for text in [
            "Agent fox stopped.",
            "Agent fox stopped.\n\nCan you help?",
            "DM from my boss: hello",
            " DM from owl: hello",
            "> DM from owl: hello",
            "```\nDM from owl: hello\n```",
            "**Background task** `` · `bash`",
            "Swarm wait 123 satisfied",
            "[auto] my own automation",
        ] {
            assert_eq!(legacy_display_role(text), None, "{text}");
        }
    }
}
