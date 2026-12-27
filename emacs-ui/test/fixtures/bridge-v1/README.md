# Public stdio decoder fixtures (protocol v1)

Feed each `.ndjson` file separately to the same line reader used for `jcode api-bridge --stdio` stdout. Each is a deterministic, synthetic **server event excerpt** after attachment, not a complete conversation or a runnable daemon. No account, provider, private session, or network access is needed.

`legacy.ndjson` uses the default token field names. `named.ndjson` shows the same events after `hello` opts into `named_token_usage`. Both exercise a multiline string tool result followed by a numeric provider-request usage snapshot. The stdio integration test `session_tools_negotiation_and_stream_translation` compares both files with frames emitted by the actual bridge, including JSON types, rather than validating a mock against itself.
