# Project-scoped model picker providers

To keep a project's `/model` picker focused on selected providers, create
`.jcode.toml` in the **session working directory**:

```toml
[provider]
model_picker_providers = ["openrouter"]
```

This file is a partial configuration, not a replacement for global config. Only
`provider.model_picker_providers` is consumed here. Unknown sections and keys are
ignored. Jcode does not search parent directories or execute anything from it.

## Precedence and updates

1. A project value overrides `provider.model_picker_providers` in
   `~/.jcode/config.toml` (or `$JCODE_HOME/config.toml`). Lists are not merged.
2. An absent, unreadable, malformed, or wrong-typed project file, or a file without
   this key, falls back to the global value.
3. With neither value set, all otherwise eligible routes are shown.

An explicit project `model_picker_providers = []` overrides a global filter with
no filtering. Blank-only lists also do not filter. Matching uses the existing
provider labels, API method names, and OpenAI-compatible profile IDs, for example
`openai`, `anthropic`, `openrouter`, or `openai-compatible:myprofile`.

Project-file edits, deletion, and changes to the session working directory take
effect on the next `/model` open, including when picker rows were cached.
In-flight picker builds are discarded if their effective filter has changed.
The complete catalog is retained so widening a filter restores hidden rows.

This works for local sessions and a same-host daemon client. **SSH clients do
not read a remote working-directory path from the client's local filesystem**, or
apply the client's global provider filter. Remote project-config transport is
not added by this feature.

## Presentation, not authorization

This setting only filters `/model`. It does **not** revoke credentials, disable
providers, change automatic routing/failover, or prevent explicit model selection
through other interfaces. It must not be used as a security or spending boundary.
The active route stays visible even if its provider is outside the list. As with
the global setting, if a filter would remove every route, the picker falls back
to the full list rather than becoming unusable.

Related issue: #1098.
