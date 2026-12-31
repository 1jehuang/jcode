# AI-generated descriptions

Set any combination in `~/.jcode/config.toml` on the machine running the agent:

```toml
[descriptions]
titles = "minimal"
tool_intents = "never"
intermediate_explanations = "adaptive"
```

Omit a key to keep its existing behavior: optional Todo plan titles, required display intents and no extra narration instructions. Remove the section to restore all defaults.

| Value | `titles` | `tool_intents` | `intermediate_explanations` |
| --- | --- | --- | --- |
| `always` | Whenever sending a Todo plan | Every call | Each step |
| `adaptive` | When a useful name emerges or scope changes | When the purpose is unclear | Milestones or changes of direction |
| `minimal` | Once for a substantial plan | Risky calls only | Long waits or major setbacks |
| `never` | Remove `plan.title` | Remove display intents, including batch entries | Request no progress narration |

These are generation instructions, not filters or fixed quotas. Models can still volunteer text. Errors, questions, final answers, Todo tasks and intent assessments are not suppressed. Existing titles, manual names and local first-message fallbacks remain available. Neither SDK custom definitions nor MCP servers' own `intent` arguments are display metadata.

`adaptive` and `minimal` make display intents optional. Strict providers may still emit `"intent":null`. `never` removes the field before provider normalization. No extra inference calls are made.

## Token estimates

Using roughly four English characters per token, each configured instruction costs about 10–25 input tokens before caching. Omitting `,"intent":"Inspect the current tool schema"` saves about 11 output tokens per call (about 110 over ten calls), vs. about 7 if replaced by `,"intent":null`. Omitting `,"title":"Tool schema settings"` saves about 8 tokens per plan. Skipping a 160-character update saves roughly 40 tokens. Actual savings depend on provider, tokenizer, caching and model behavior.
