# Account routing priorities

These behaviors describe the local router. Serverless uses a tenant-vault
transport and is not yet functionally identical. See
[the serverless parity audit](audits/SERVERLESS_ROUTING_PARITY_2026_12_05.md)
for shared policy coverage, remaining gaps and rollout requirements.

Fresh sessions select a ready account from the highest available priority tier in
the automatic account pool. A saved default model is preferred on that account
when supported. It does not pin new sessions to the last-used login. Explicit
CLI/environment provider selections still take precedence, and existing sessions
keep their current account.

Lower numeric values have higher priority. Account rows communicate priority
through dimming only, without numeric badges. Accounts in the same tier keep their pool order. Failover
cycles within a tier before considering lower-priority accounts. Exhausted or
unavailable accounts are skipped while a ready account exists.

## Saved accounts for one run

Use `--account` before a command to pin its session to a saved Claude or OpenAI
account. `run` also accepts the flag after the command:

```sh
jcode --account claude-work
jcode --account openai-work --model openai-oauth:gpt-5.5
jcode --ssh build-host --account host-work
jcode --account openai-work repl
jcode --account claude-work connect
jcode --provider claude run --account claude-work "Review this change"
jcode --provider openai run --account user@example.com "Review this change"
```

Labels match exactly; email matching ignores case and rejects ambiguous
workspaces or accounts. Repeat the flag once per provider to retain both
families. The account choice follows the saved identity through a rename and
refuses a removed or replaced record. It does not change saved defaults or
other windows. A `run --account` choice overrides that provider's earlier
`--account` choice and keeps the other family.

Interactive, self-dev, SSH, and `connect` clients use accounts saved on their
runtime host, including when a custom local socket points to another daemon.
They wait for the host to confirm the saved selection before sending prompts.
A reconnect keeps the original identity. If the host loses or expires the
pending attempt, or recreates the session runtime, restart with an explicit
account choice. A later manual
selection takes precedence over a startup attempt waiting for the session.
`run` and standalone `repl` resolve accounts locally before startup waits.

With `--resume <session-id>`, explicit account choices replace those families'
saved pins and preserve the others. A requested model is validated against the
selected account. Explicit API billing, such as `--provider openai-api`, keeps
using the configured API key while retaining the saved OAuth pin for later.
Serverless sessions and commands without a conversation reject this option.

## Automatic defaults

### Manual account hot-swapping

In chat, press `Ctrl+Alt+J` for the next saved OAuth account or `Ctrl+Alt+K`
for the previous one. Cycling wraps at either end, traverses Claude accounts
then OpenAI accounts, and preserves your input draft. These shortcuts switch
immediately using the normal account-switch path. They skip API keys and
management actions such as add, replace, and remove. Remote sessions use only
the daemon-reported account inventory, never local credentials.

The header's active-account marker follows the daemon's confirmed session
credential, not the global preferred login or an unacknowledged request. A
same-provider account switch preserves the selected model. If a response is
still running, the switch waits until the session is idle. Repeated presses
continue from the latest requested account while that switch is pending.

### Plan-based priorities

The plan label is read from locally stored account metadata, without a network
request in the rendering or routing path:

- Claude: the saved `subscription_type`, populated by the profile fetch from
  `organization.organization_type`. Known Max rate-limit tiers distinguish 5x
  and 20x. An explicit `organization.subscription_type`, if provided, wins.
- OpenAI: `chatgpt_plan_type` in the saved ID token, falling back to the access token.

Known Claude Max and OpenAI Pro/ProMax plans default to P1. Standard subscriptions
and unknown plans default to P2. Known free plans and metered API keys default to
P3. These are routing heuristics, not price or remaining-credit estimates. Unknown
plan names are not treated as premium plans. A plan hint never authorizes billing.

Manual priority overrides take precedence over detected subscription metadata.
Resetting an account's priority to automatic removes only its override, not its
pool membership. Setting a priority never enrolls an account in automatic routing.

In `/account`, select a credential and press `[` for higher priority, `]` for
lower priority, or `Ctrl+R` to restore automatic plan-based priority. The picker
shows the plan when known and labels unknown plans explicitly. Normalized
brightness makes lower-priority identities subtly dimmer, never brighter than
their original colors, while
status dots and usage-limit colors keep their existing meaning.

Missing Claude plan metadata is backfilled asynchronously through the normal
profile endpoint at startup. At most two requests run concurrently. Each account
is attempted no more than once per fifteen minutes per process, including failed
attempts, and no network request blocks startup routing or rendering.

Preferences are stored in `~/.jcode/account-pool.json`. Its optional `priorities`
object maps account keys such as `openai:openai-fox` or `openai-api` to zero-based
priority values. Older files without this object continue to load.

API keys remain manual unless explicitly added to the pool. Antigravity is also
manual by default. Exclusion takes precedence over membership if a file contains
conflicting entries. Accounts remain available for explicit manual selection.
