# Private Firefox for Jcode Mobile

One paired iPhone controls a separate Linux Firefox window over a direct,
pinned TLS connection. Jcode chat, the model and the relay are not in the
control channel. Your normal browser tab, cookies, clipboard and profile
are not imported. You may need to sign in again. Disconnecting closes the
private Firefox process, not necessarily your account or extension session.

## Where the product, information and payment go

1. **Find:** Jcode uses ordinary web search and public merchant pages, not a
   commerce network. The model sees the shopping request and public listing.
   A displayed price is an observation, not a binding order total.
2. **Review:** A chat link carries a store, public item ID and suggested
   quantity, or just a hostname. In Jcode Mobile, check these independently
   of the link label. Choose **Take Control**, authenticate, then **Open
   listing in Firefox** or choose a blank window. Nothing is added to a cart.
3. **Fill:** From your phone, check the actual site, seller, variant, cart and
   checkout form. Use your existing vault's picker in the private Linux
   Firefox profile. Optional Quick Fill actions are separate for identity
   and card. This is not a Jcode-hosted vault. The extension and browser
   handle the information, and the paired phone receives the browser view.
   The site or a payment frame may read filled fields **before** submission.
4. **Pay:** Check the address, delivery, fees, currency and final total, then
   submit **yourself** on the merchant's site. The store and its payment
   provider process the order, not Jcode. The agent cannot see the private
   checkout screen or obtain a receipt through this channel.
5. **Return (optional):** On the original site, tap **Return to agent**.
   Inspect the exact message, then choose **Send and return**. The phone
   sends a normal message to the same chat using only the original public
   target and fixed instructions. The agent continues in its ordinary browser.
   The private session stays connected to the phone, not the agent. **Done**
   closes it without sending a message.

While the private tab is held, its browser is still running. No new frames
are requested. Tap the original suggestion or a resume link in the same chat,
then use Face ID or Touch ID to return to the same Firefox window. A suggested
scroll is a proposal: the app checks the original HTTPS host and displayed
frame and requires your confirmation. This also needs evidence of page focus
from an already enabled vault menu, card or identity option. It never uses
the shortcut. Leave shortcuts off if you prefer and scroll manually.
There are no step links for typing, clicking, filling, paying, or reading the
page. No authenticated cookies, screenshots, form contents, redirect URLs or
receipts are returned. Switching chats, backgrounding, capture or loss of
the original connection can end the session. Returning does not reset the
2-minute idle or 15-minute total limit.

### Give a shopping agent the public handoff

Copy [the shopping skill](skills/private-checkout/SKILL.md) to
`~/.jcode/skills/private-checkout/SKILL.md` on the computer running your
agent, then refresh the skill list or restart Jcode. For example, ask
`/private-checkout Find a flat 34-inch stone bath mat and send me the best match.`
The skill works without access to the service account. You can also generate
links directly with the unprivileged CLI:

```sh
jcode-private-firefox suggest homedepot 329867052 --quantity 1
jcode-private-firefox request shop.example
```

`suggest` prints a Markdown link like
`jcode-private://item/v1/homedepot/329867052/1`. US listing formats are
Home Depot Internet number (9 digits, opens an item search), Amazon ASIN
(10 uppercase ASCII letters or digits), Walmart item ID (5 to 15 digits),
and Target TCIN (8 digits). Numeric IDs except ASIN cannot start with zero.
Quantity 1 to 9 is a reminder only. The phone and helper independently check
the identifier. The helper constructs the public destination, not a checkout
URL, cart, sign-in link or token. Redirects, prices and available variants
can change. For other stores use `request` to suggest only the HTTPS root.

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
justrust build --remote --release --locked
justrust test --locked
justrust clippy --locked --all-targets -- -D warnings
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
ExecStart=/usr/local/bin/jcode-private-firefox serve --vault-menu --last-card-on checkout.example --last-identity-on checkout.example
```

Replace the example with an exact trusted HTTPS hostname. Do not include a
scheme, wildcard, path or port. Repeat `--last-card-on` or `--last-identity-on`
separately for each site. One does not grant the other. Restart the service
after editing, with no session open. Updated phones can choose **Older
computer (no identity)** for a blank window or hostname on an older helper.
Product links require an updated helper. There is no automatic retry.

- **Vault** sends Ctrl+Shift+U. Use `--vault-menu` only if that key opens
  your vault's menu and cannot fill or submit. Check the actual Linux profile.
  [Firefox on Linux](https://support.mozilla.org/en-US/kb/keyboard-shortcuts-perform-firefox-tasks-quickly)
  reserves Ctrl+Shift+Y for Downloads. The [Bitwarden extension manifest](https://github.com/bitwarden/clients/blob/main/apps/browser/src/manifest.json)
  suggests Ctrl+Shift+U on Linux. If this conflicts, use the toolbar icon
  from the phone. Never enable conflicting shortcuts to try them in sequence.
- For **Quick Fill**, open `about:addons` in Firefox. Use the gear →
  [Manage Extension Shortcuts](https://support.mozilla.org/en-US/kb/manage-extension-shortcuts-firefox).
  Select the field for the **last-used card** (Ctrl+Shift+7) or **last-used
  identity** (Ctrl+Shift+8) command. Verify the row, choose the corresponding
  setup action and authenticate. Verify each saved binding independently.
  If your extension has no matching command or the key conflicts, leave that
  option off and use the picker. The helper confirms a
  focused shortcut field, not what the selected extension will do. The
  menu command is disabled on that screen so it cannot record its key.
- At the approved site, verify the whole tab address and form. Close any popups and
  tap a blank area of the page, not a text box or the address bar. Menu and
  fill commands require a focused HTTPS page. Each Quick Fill requires
  its own fresh biometric check. The helper verifies the Firefox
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

## Offline demo, not a payment adapter

Only on a test installation, enable `serve --sandbox-checkout` and use
`jcode-private-firefox suggest sandbox flat-stone-34-white`. It is disabled
by default. The native screen displays one fixed fictitious order at
`shop.example`, a $59.00 item plus $0 shipping and $5.31 tax. A separate
biometric approval covers the exact one-time $64.31 USD offer, including its
test delivery and test wallet. It does not start Firefox, open a vault,
contact a payment service or spend money. A reused request checks the local
record instead of placing another order. An interrupted dispatch without a
receipt stays unknown and is never automatically repeated. No part of this
test authorizes an order at a real store.

## Offline verification

After building the release binary, run `python3 tests/acceptance.py` as an
unprivileged user with network and user namespaces, iproute2, bubblewrap,
OpenSSL, certutil, zbarimg, Python cryptography and Pillow. The fixture uses
loopback in a new network and PID namespace, a disposable profile, a
simulated phone and a synthetic HTTPS page. It does not test a real card,
physical phone or vendor vault.

Run `python3 -B tests/checkout.py` for the listing startup, disabled demo,
changed approval, replay, receipt recovery and uncertain outcome checks.
The merchant hostname resolves only to the isolated local fixture.

To also check actual WebExtension delivery, use `python3 -B tests/extension.py`
with xdotool, the Linux Firefox launcher at `/usr/bin/firefox` and a separate
native binary at `/usr/lib/firefox/firefox`. This optional UI test targets
Firefox 161 en-US on the helper's fixed 800×1040 display. It loads a temporary,
test extension limited to a synthetic HTTPS form in the jail. It checks
the menu and both dummy field values, then verifies only the simulated
phone's final tap submits the empty fixture request. No remote debugging
or test driver is added to the service.
