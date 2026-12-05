# macOS browser targeting

The browser tool uses Browser Agent Bridge for Firefox, Chrome, Chromium, Edge,
Brave and Opera, and native AppleScript for Safari. Explicit requests select the
requested browser rather than accepting a different Chromium browser's reply.

## Setup and ownership

Use `jcode browser status <browser>` to inspect readiness and
`jcode browser setup <browser>` for installation or repair. A Chromium detector
repair only rewrites the known legacy detector or recognizes its exact repaired
form. An unfamiliar detector is left intact and reported.

Safari requires normal macOS Automation approval and Safari's **Allow JavaScript
from Apple Events** setting. Setup can request Automation consent. Status never
requests consent; it uses a constant, nonmutating JavaScript probe to check the
existing setting. Jcode does not change Safari preferences or permission stores.
No extension or Xcode installation is needed for the native adapter.

Safari page operations require a Jcode session identity and a dedicated window
created for that session. Handles include the native window ID and an owned-page
token. Layout, URL or document changes invalidate the handle. Existing user
windows are metadata only and cannot be adopted. Cleanup requires the ownership
token and never closes a window based only on a matching URL. Handles expire with
the daemon process.

The macOS extension bridge requires an explicit positive tab ID for page actions.
A managed session or window ID alone does not establish page scope. Composite,
unknown and fork-routed commands are rejected. Upload and screenshot capture are
also rejected where the bridge cannot retain the requested tab scope. New tabs
return identity without implicit page content. Tab listing remains global and
does not create an agent window.

Native-host discovery verifies the executable, parent browser, user, listener and
process lifetime. The selected endpoint is captured for status/capability probes;
rechecks do not silently select a replacement listener. OS probes have deadlines
and async callers run them on blocking workers. Missing identity fails closed.

Safari provides top-frame DOM operations and synthetic input events. It does not
provide trusted native input, screenshots, frame enumeration or file upload.
Safari exposes no durable tab ID, so concurrent manual tab replacement during an
explicit navigation cannot be distinguished perfectly. Create a fresh dedicated
session when a handle is invalidated.

## Offline regressions

Use disposable `JCODE_HOME`, `JCODE_TEST_SESSION=1`, and the same private `TMPDIR`
for isolated servers and clients. Disable browser autolaunch and bridge updates
for fixture tests. Normal test runs leave the live-browser workflows ignored.

```bash
JCODE_BROWSER=firefox JCODE_BROWSER_AUTOLAUNCH=0 JCODE_BROWSER_AUTO_UPDATE=0 \
  cargo test -p jcode-base --no-default-features --lib browser -- \
    --skip generated_applescript_compiles_without_execution
JCODE_BROWSER=firefox JCODE_BROWSER_AUTOLAUNCH=0 JCODE_BROWSER_AUTO_UPDATE=0 \
  cargo test -p jcode-app-core --no-default-features --lib tool::browser
```

These tests cover scope serialization, wrong-browser rejection, endpoint/process
fixtures, session ownership, bounded subprocesses, redaction and local script
construction. Tests which interpret JavaScript use a synthetic document, without
a browser. The application-specific AppleScript compiler check is separate from
pure script interpretation.

## Optional live validation

The ignored `live_macos_browser_core_workflow` and
`live_macos_bridge_explicit_tab_ignores_selected_decoy` tests require installed,
approved integrations and deliberately open disposable loopback pages. Set
`JCODE_BROWSER_LIVE_BROWSER` to one supported browser and run only that ignored
test. They do not require a model credential. Do not mix their results with the
offline tests or infer native behavior from compilation alone.

Cleanup must verify exact fixture identity before closing a tab or window. If
identity cannot be verified, retain it rather than touching another page. Stop
isolated daemons and background work before removing their temporary directories.
