//! Layout and feedback for the Accounts page.
use super::{Columns, GatewayStatusSnapshot};

impl Columns {
    pub(super) fn accounts(width: usize) -> Self {
        let os = if width >= 84 { 7 } else { 0 };
        let status = if width >= 86 { 13 } else { 0 };
        let quota = if width >= 55 { 16 } else { 12 };
        let sub = if width >= 55 { 12 } else { 8 };
        let hardware = 12;
        let gaps = 3 + usize::from(os > 0) + usize::from(status > 0);
        let free = width.saturating_sub(os + status + quota + sub + hardware + gaps);
        let feedback = if free >= 25 {
            (free / 3).max(8).max(free.saturating_sub(46))
        } else {
            0
        };
        let email = free
            .saturating_sub(feedback + usize::from(feedback > 0))
            .min(45);
        Self([
            status, email, 0, 0, 0, 0, 0, 0, os, 0, quota, sub, 0, hardware, 0, 0, 0, 0, 0, 0,
            feedback,
        ])
    }
}

pub(super) fn feedback(snap: &GatewayStatusSnapshot, tenant: &str) -> Option<String> {
    let rating = snap
        .onboarding
        .iter()
        .find(|o| o.tenant_id == tenant)?
        .feedback
        .as_ref()?;
    Some(match rating.rating {
        Some(score) => format!("{score}/5 {}", rating.comment),
        None => rating.comment.clone(),
    })
}
