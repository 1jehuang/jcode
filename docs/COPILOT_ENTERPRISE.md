# GitHub Copilot Enterprise

Sign in to a GitHub Enterprise hostname with the GitHub OAuth device flow:

```sh
jcode login copilot --enterprise-url example.ghe.com
# --github-host is an alias for --enterprise-url.
```

Interactive terminal login offers public GitHub or an enterprise hostname. For
headless login, select the host when starting the flow:

```sh
jcode login copilot --github-host example.ghe.com --print-auth-url --json --flow-id work
jcode login copilot --complete --json --flow-id work
# Or cancel that pending flow:
jcode login copilot --cancel --flow-id work
```

A pending flow retains its original host. Changing settings, replacing the flow,
or cancelling it prevents that flow from replacing saved credentials. A normal
login checks that GitHub accepts the token for Copilot before saving the host;
`--no-validate` retains the explicit opt-out from that entitlement check. Other
hosts' saved credentials remain available. A Jcode-saved grant takes precedence
over older imports for that host, while environment tokens remain explicit
overrides. Use `--github-host github.com` to return to public GitHub.

The selected host is stored as `provider.copilot_enterprise_url` in `config.toml`.
The TUI's Copilot login uses that configured host. After login, select the desired
route in `/model`; completion refreshes the catalog without switching the
conversation. Existing provider instances and forks retain the host they captured
when constructed. Start a new session to use a changed host. Model discovery and
explicit refresh use each instance's Copilot API, preserve the last good catalog
on failure, and keep each endpoint's disk cache separate.

For `example.ghe.com`, GitHub REST/token exchange uses `api.example.ghe.com` and
Copilot requests use `copilot-api.example.ghe.com`. Other enterprise hostnames use
GitHub's `/api/v3` REST root and `copilot-api.<hostname>`. HTTPS DNS hostnames are
accepted; paths, ports, IP addresses, and embedded credentials are rejected. A
self-hosted deployment must provide compatible OAuth/device, token-exchange,
Copilot catalog, and inference endpoints. This does not add a PAT-specific direct
Copilot CLI authentication flow or configure a new OAuth application.

Existing `COPILOT_GITHUB_TOKEN`, `GH_TOKEN`, and `GITHUB_TOKEN` environment variables
remain explicit token overrides for the selected host. File imports still require
consent; enterprise imports use matching host entries and do not reuse unscoped
OpenCode or Pi credentials. GHE.com routing follows the [GitHub REST API
root](https://docs.github.com/en/enterprise-cloud%40latest/rest/meta/meta) and
[Copilot enterprise API
configuration](https://docs.github.com/en/copilot/how-tos/copilot-in-your-ide/customize-copilot/extend-copilot-with-tools-and-context/enterprise-configuration).
