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

Automatic routing prefers individual plans, including free plans, over known
organizational plans. The default tiers, in order, are:

| Tier | Priority (zero-based) | Accounts |
| --- | --- | --- |
| P1 | `0` | Claude Max (including 5x and 20x), OpenAI Pro and ProMax |
| P2 | `1` | Standard plans such as Claude Pro and OpenAI Plus, and unknown or missing plans |
| P3 | `2` | Free plans |
| P4 | `3` | Team, Business, Enterprise and Edu (including Claude Education) |
| P5 | `4` | Metered API keys explicitly added to the pool |

Jcode never infers a plan from an account label, username or email address.
These tiers do not estimate prices or remaining credits. A plan hint never
authorizes billing.

Manual priority overrides take precedence over detected subscription metadata.
Resetting an account's priority to automatic removes only its override, not its
pool membership. Setting a priority never enrolls an account in automatic routing.

### Mobile new tabs

Direct Cloud previews the first eligible account for the selected provider when
a blank tab connects or changes models. The preview is not a pin. If health or
quota changes before sending, the runtime can still choose another account.
Mobile shows limits only for a unique, fresh match to the provider and masked
login. The full inventory remains available in the accounts drawer.

Existing serverless vaults receive the new priorities and optional masked login
on the next routing manifest upload from an updated client. Older manifests
still work, but may only identify the authentication method.

### Adjusting priorities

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

## OpenAI API key monthly cap (optional)

If your OpenAI project key already has a monthly USD spending limit, its
Account router row can show `monthly cap: ~$12.35 left`. This estimates the
key's cap minus its reported costs since the start of the UTC month. Costs can
lag. This is **not** the organization's prepaid credit balance, a guarantee of
available funds, or a ChatGPT subscription quota. Check OpenAI Platform's
Billing overview for prepaid funds.

Keep your regular `OPENAI_API_KEY` configured as usual. To opt in, put these
settings in the local `~/.config/jcode/openai-admin.env` file (owner-only,
mode `0600`). Environment variables with the same names take precedence.

```dotenv
JCODE_OPENAI_API_KEY_ID=key_...
OPENAI_PROJECT_ID=proj_...
OPENAI_ADMIN_API_KEY=<admin credential>
```

Use the project's key **ID**, not its secret, on the first line. The admin
credential is privileged. Keep it out of source control, router exports and
chat. It must be able to read project key metadata and organization costs.
Remove `JCODE_OPENAI_API_KEY_ID` to disable the feature.

The local TUI checks the key's ID and redacted value against your configured
key and refreshes about every five minutes while the row is eligible. It omits
the amount for unavailable or mismatched data, missing caps, SSH inventories,
and vault-only credentials. This does not add a key to the pool, change a
limit, buy credits, or affect routing.
