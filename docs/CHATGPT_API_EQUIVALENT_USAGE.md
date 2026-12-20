# ChatGPT OAuth API-equivalent usage

The Accounts views show locally recorded ChatGPT OAuth token usage and its estimated equivalent API cost. These estimates are **not charges to the ChatGPT subscription**, invoices, or an account balance.

## Monitor ChatGPT credits

Run `/usage openai` or `jcode usage` to see the **Workspace credits** reported
by ChatGPT for a workspace plan. Personal accounts show **Codex credits**.
These are credits, not API dollars or banked resets. A shared balance can change
because of other members, top-ups, or expirations. It cannot establish what
one session spent. Reaching an included limit does not prove a debit.

For a timestamped reading, use the same local account reports in JSON:

```sh
jcode usage --json | jq '.providers[] | select(.openai_credits.workspace == true) | {provider_name, openai_credits}'
```

`balance` is a number when supplied. A zero is distinct from `null`, which
means the amount was not reported, even if `has_credits` is true. Missing
reports have no `openai_credits` field. `observed_at` is the UTC time Jcode
read the credit information, not the time of the last charge. Cached reads
keep that timestamp. The monitor uses the existing OAuth usage check and
does not change billing, routing, or spend controls.

## Time periods and scope

- **Today** uses the machine's local calendar date, starting at local midnight, rather than a rolling 24-hour or UTC window.
- **Lifetime** accumulates usage since Jcode began recording it, with the first-recorded timestamp shown when available.
- Only usage observed by this Jcode installation is counted. ChatGPT website activity and other clients are not included.
- Historical session token counts are not backfilled because they do not reliably identify the credential and model for each response.
- Usage is separated by saved OAuth account label. The record is stored locally in `openai_oauth_usage.json` under the Jcode data directory, independently of actual API-key spend.

## Cost calculation

The tracker uses Jcode's curated OpenAI API price table for the response's model and service tier. OpenAI input token totals include cached input, so the estimate charges uncached input at the normal input rate, cached input at the cached-input rate, and output at the output rate. Reasoning tokens already included in output are not added again.

Unknown model prices and incomplete usage reports are shown explicitly, not silently priced as free. A mixed total reports the known estimate plus unknown cost. No recorded usage is distinct from a measured zero-dollar result.

GPT-6 Astra rates were verified against [OpenAI's model documentation](https://developers.openai.com/api/docs/models/gpt-6-astra) on 2026-09-07: $10 input, $1 cached input, and $50 output per million tokens, with Flex at half and Fast at twice the standard rates. Requests exceeding 272,000 input tokens apply twice the input/cache rates and 1.5 times the output rates to the full request. The estimate covers reported input, cached-input, and output tokens, not separately unreported cache-write fees or hosted-tool charges.

## Surfaces

The account details in the terminal and desktop expose the same today and lifetime summaries. The CLI's `jcode usage --json` includes these details in the matching provider report's `extra_info`, so clients do not need to read the ledger directly or compute subscription billing.
