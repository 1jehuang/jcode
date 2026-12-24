# Private Firefox for Jcode Mobile

One paired iPhone controls a separate Linux Firefox window over a direct,
pinned TLS connection. Jcode chat, the model and the relay are not in the
control channel. Your normal browser tab, cookies, clipboard and profile
are not imported. You may need to sign in again. Disconnecting closes the
private Firefox process, not necessarily your account or extension session.

## Before installing

Trust the computer, phone, browser, extension and site. A filled site can
read values before you press Submit. Verify the full address, account, form
and card yourself. Never post the QR, private screenshots or field values
in a conversation. This is not a defense against a compromised endpoint.

The agent must not have root, passwordless sudo to the service user, access
to its terminal or files, or permission to replace the installed program,
unit or browser. Use a reviewed build and a trusted **human-operated**
terminal outside the agent's account. A second browser profile under the
agent's account is insufficient.

## Linux setup

Use a native Firefox installation at `/usr/bin/firefox`, Xvfb, xset,
dbus-run-session, AT-SPI2 with the GTK bridge, a US X11 keymap and systemd.
The helper needs Firefox itself to own the window. A launcher that hands
off to another process is not supported. Build with Rust, a C compiler and
CMake from `tools/private-firefox`:

```sh
cargo build --release --locked
cargo test --release --locked
cargo clippy --release --locked --all-targets -- -D warnings
```

For a new installation, first confirm the account and paths are unused.
These are administrator steps, not agent commands:

```sh
sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin \
  --home-dir /var/lib/jcode-private-firefox jcode-private
sudo install -d -m 0700 -o jcode-private -g jcode-private /var/lib/jcode-private-firefox
sudo install -o root -g root -m 0755 target/release/jcode-private-firefox /usr/local/bin/
sudo install -o root -g root -m 0644 jcode-private-firefox.service /etc/systemd/system/
sudo systemctl daemon-reload
```

1. Choose a stable, reachable LAN or VPN IPv4 address on the computer and
   a free port from 1024 to 65535. The allowed ranges are 10/8, 172.16/12,
   192.168/16 and 100.64/10. Restrict the firewall to the phone when possible.
   Do not forward the port publicly.
2. In your trusted terminal, replace the example address and run
   `sudo -u jcode-private /usr/local/bin/jcode-private-firefox pair 192.168.1.40:27483`.
3. Open **Settings → Private Firefox → Scan pairing code** on the phone.
   Scan that terminal only. Check the full address and port on both screens,
   choose **Pair Computer** and authenticate. The one-time code expires in
   two minutes. A device passcode, enrolled biometrics, camera permission
   and access to the private network are required.
4. After the terminal confirms pairing, run
   `sudo systemctl start jcode-private-firefox`. Enable on boot separately
   only if you want it to keep listening. The service cannot enroll phones.
5. Tap **Take Control** and authenticate again. Try a test account with dummy
   data first. Use **Keys → URL**, then **Type → Insert** and **Keys → Enter**
   for an address. Enter can submit a form. Pinch to zoom. Tap **Done** to
   disconnect.

## Vaults and shortcuts

Install the trusted Firefox extension in this separate profile from
Firefox's Add-ons Manager. Unlock it and pick entries in Firefox from the
phone. The extension decides which items it can fill. No vault password,
card number or item identifier needs to go to an agent.

- [Bitwarden](https://bitwarden.com/help/auto-fill-card-id/) supports a
  browser card picker and a configurable last-used card command. That
  [shortcut](https://bitwarden.com/help/keyboard-shortcuts/) is unassigned
  by default.
- [1Password](https://support.1password.com/credit-card-address-filling/) and
  [Proton Pass](https://proton.me/support/pass-browser-extension) provide
  their own browser controls. Use those directly. Do not assume card
  support, plan requirements or keyboard bindings match Bitwarden.
- Other compatible extensions can work manually. An external unlock app,
  an extra OS window or unsupported input may require a different workflow.
  There is no universal Quick Fill API or compatibility guarantee.

The service defaults to **manual only**. For optional shortcuts, use
`sudo systemctl edit jcode-private-firefox` from the trusted terminal.
Include only the switches you need:

```ini
[Service]
ExecStart=
ExecStart=/usr/local/bin/jcode-private-firefox serve --vault-menu --last-card-on checkout.example
```

Replace the example with an exact trusted HTTPS hostname. Do not include a
scheme, wildcard, path or port. Repeat `--last-card-on` to add another site.
Restart the service after editing, with no session open.

- **Vault** sends Ctrl+Shift+U. Use `--vault-menu` only if that key opens
  your vault's menu and cannot fill or submit. Check the actual Linux profile.
  [Firefox on Linux](https://support.mozilla.org/en-US/kb/keyboard-shortcuts-perform-firefox-tasks-quickly)
  reserves Ctrl+Shift+Y for Downloads. The [Bitwarden extension manifest](https://github.com/bitwarden/clients/blob/main/apps/browser/src/manifest.json)
  suggests Ctrl+Shift+U on Linux. If this conflicts, use the toolbar icon
  from the phone. Never enable conflicting shortcuts to try them in sequence.
- For **Quick Fill**, open `about:addons` in Firefox. Use the gear →
  [Manage Extension Shortcuts](https://support.mozilla.org/en-US/kb/manage-extension-shortcuts-firefox).
  Select the field for the **last-used card** command. Verify the row,
  choose **Set card shortcut** and authenticate. Check that Firefox saved
  Ctrl+Shift+7 on that command with no conflicts. The helper confirms a
  focused shortcut field, not what the selected extension will do. The
  menu command is disabled on that screen so it cannot record its key.
- At the approved site, verify the whole tab address and form. Close any popups and
  tap a blank area of the page, not a text box or the address bar. Both
  shortcuts require a focused HTTPS page. **Quick Fill last card** requires
  a fresh biometric check. The helper verifies the Firefox
  security indicator, top-level host, target and displayed pixels. It does
  not certify the contents of embedded frames. Use the picker if unsure.
- A sent shortcut is a request, not proof of a fill. A browser or site may
  intercept it. Check the actual result before trying again. There is no
  automatic payment command.

## Requests, disconnection and revocation

`jcode-private-firefox request checkout.example` prints a Markdown link. It
never opens a browser, pairs, or contacts a phone. The only input is a
lowercase ASCII DNS hostname. Chat cannot supply an address for pairing,
select a vault entry or authorize a shortcut. The user can decline, open a
blank window, or open the HTTPS root of the reviewed suggestion.

Sessions end after 2 minutes without an accepted user action or 15 minutes
total. The browser closes on detected disconnect. A network partition may
delay detection until the deadline. Closing cannot undo a sent action.
Inspect the site before repeating anything with an uncertain result.

To revoke a phone, stop the service, then use the trusted terminal:

```sh
sudo systemctl stop jcode-private-firefox
sudo -u jcode-private /usr/local/bin/jcode-private-firefox unpair
```

**Remove Pairing** on the phone deletes only that device's local record.
Revoke on the computer as well. Revocation retains the private profile,
including possible sign-ins. Sign out or lock the vault separately. Revoke
and pair again after an address change, lost acknowledgement, lost phone or
biometric enrollment change. Never overwrite an existing pairing to retry.

## Offline verification

After building the release binary, run `python3 tests/acceptance.py` as an
unprivileged user with network and user namespaces, iproute2, bubblewrap,
OpenSSL, certutil, zbarimg, Python cryptography and Pillow. The fixture uses
loopback in a new network and PID namespace, a disposable profile, a
simulated phone and a synthetic HTTPS page. It does not test a real card,
physical phone or vendor vault.

To also check actual WebExtension delivery, use `python3 -B tests/extension.py`
with xdotool, the Linux Firefox launcher at `/usr/bin/firefox` and a separate
native binary at `/usr/lib/firefox/firefox`. This optional UI test targets
Firefox 161 en-US on the helper's fixed 800×1040 display. It loads a temporary,
permission-free test extension in the jail. The browser menu and extension
command produce different visible markers. The local page has no competing
key handler. No remote debugging or test driver is added to the service.
