// Generated from verification/hosted/form/Gates.form. Do not edit.

pub fn account(present: bool, remote: bool, same_owner: bool) -> bool {
    present && remote && same_owner
}

pub fn turn(same_request: bool, same_owner: bool, same_session: bool) -> bool {
    same_request && same_owner && same_session
}

pub fn active(live: bool, remote: bool, before_expiry: bool) -> bool {
    live && remote && before_expiry
}

pub fn renew(active: bool, authenticated: bool, extends: bool) -> bool {
    active && authenticated && extends
}

pub fn selection(active: bool, env: bool, current: bool) -> bool {
    active && env && current
}

pub fn device(active: bool, scope: bool, connected: bool) -> bool {
    active && scope && connected
}

pub fn guest(active: bool, same_owner: bool, same_session: bool) -> bool {
    active && same_owner && same_session
}

pub fn source(loopback: bool, present: bool) -> bool {
    loopback && present
}

pub fn git(eligible: bool, same_command: bool, same_address: bool) -> bool {
    eligible && same_command && same_address
}
