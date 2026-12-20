# Production model-routing finite exhaustive check

Run from any directory:

```sh
python3 verification/model_routing/check.py
# Also verify the symbolic version-comparison bounds with Kani:
python3 verification/model_routing/check.py --kani
# Fast tests of extraction and the parser-only mutation:
python3 -m unittest discover -s verification/model_routing -p 'test_*.py'
# Explicit dependency-free CI mode, no justrust installation/account required:
python3 verification/model_routing/check.py --runner rustc
```

The default requires Python 3 and authenticated hosted `justrust test`. The runner temporarily
stages small dependency-free Rust crates under `verification/model_routing/.staging`
so hosted mirroring can find their sources, runs their tests with `justrust`, then
moves all artifacts into `JCODE_SCRATCH_DIR` (or the system temporary directory).
It retains generated source, complete logs and a JSON summary including SHA-256
hashes. `--artifacts /absolute/path` chooses the retained artifact directory.
No daemon, model API or user session is involved. Ignoring `.staging` in Git would
prevent hosted mirroring, so that directory is deliberately not ignored and is
empty after a completed run.

Validated on 2026-12-05 using hosted builds: **156,663 ordered catalog/tier
checks passed**, the legacy-parser negative control failed at the required
semantic assertion, **two Kani harnesses verified**, and all 13 Python
extraction/runner failure-contract tests passed. The native generated crate also runs five existing
production model-id normalization tests.

## Continuous integration and standalone mode

`.github/workflows/model-routing-proof.yml` runs only on manual dispatch. Use
`gh workflow run model-routing-proof.yml --ref <branch>` to run the Python
failure-contract tests and `check.py --runner rustc`. This mode
explicitly invokes `rustc --test --edition=2024 -O` on the dependency-free extracted
proof, then executes the resulting test binary. It does not build the repository,
use Cargo, require justrust credentials, contact a model API, or modify the default
hosted-development runner. This narrowly scoped compiler path exists so public
CI can execute the exact production-linked exhaustive checks without an account.

Both runners must produce a nonzero exhaustive-check count and reject the original
parser at the named runtime assertion. Compile errors, missing evidence, surviving
mutants, unrelated panics, timeouts and kill/command-not-found exit codes fail the
checker. A failed standalone compilation never executes an old test binary.
The workflow retains generated source, both full logs and the JSON result summary
as an artifact even on failure.

CI runs the native exhaustive domain, not Kani. The optional `--kani` remains a
separate hosted development verification, with the successful run reported above.
Combining `--runner rustc` with `--kani` is rejected rather than silently requiring
an authenticated justrust installation in standalone mode.

## What is actually executed

The runner extracts the **current production Rust bodies** from
`crates/jcode-base/src/auth/lifecycle.rs`: `ranked_flagship_for_provider` and the
contiguous policy items from `ALL_BEDROCK_MODELS` through
`newest_frontier_release`. It also embeds the real provider-core model-id module
and the current `ALL_OPENAI_MODELS` / `ALL_CLAUDE_MODELS` arrays with their default
constants. If lifecycle delegates to `auth/model_routing_policy.rs`, that production
module is embedded verbatim too. It does not
reimplement parsing, version comparison, normalization, baseline selection or
ranking. Extraction fails if the named items disappear. Generated source remains
available for inspection.

Only the data boundary is stubbed: route and activation DTO fields and a provider
normalizer that returns the input unchanged. All provider inputs are canonical
IDs, so aliases, credential identity and authentication are explicitly outside
this check. Expected winners are independently labeled by the generator, not
inferred using the production parser.

## Exact finite domain and claim

For OpenAI, OpenAI API, Azure OpenAI, Copilot, Cursor and OpenRouter, enumerate
**every ordered catalog of lengths 1, 2 and 3, including repetitions**, drawn from:

* GPT releases 70, 71 and 72, each bare, `-astra` and `-futureprofile`.
* Each release/profile in bare form, slash-qualified form, and uppercase with
  surrounding spaces and `[1m]`.
* The current first curated OpenAI model and a newer `gpt-99-mini` distractor.

For Claude, Claude API and Bedrock, likewise enumerate every ordered catalog of
lengths 1 through 3 drawn from bare Opus releases 70, 71 and 72 in the same three
normalization forms, `claude-opus-4-8`, and `claude-opus-99-mini`.

For every catalog containing at least one generated eligible release, assert that
the production selector returns an entry at the **highest generated release**.
No assertion is made for catalogs with only distractors. Ties permit any entry at
the highest release. Each production `NON_FLAGSHIP_TIER_WORDS` entry is also tested
as both a direct suffix and after a named profile at release 99, in both orders
against an eligible release 70, for every corresponding provider. That check
asserts the tier does not displace the eligible flagship.

This is a complete exhaustive check of that finite domain, not a theorem over
all strings, release numbers, catalog lengths or provider families. In particular,
it does not prove cross-family preference, Gemini/Grok policy, dates, provider
aliases, unbounded numeric components, overflow behavior or refresh/network
correctness. Future changes that move the curated baseline to release 70 or beyond
require updating the synthetic release domain.

## Negative control and proof limitations

The second generated crate substitutes **only** the parser with the verbatim
pre-fix production parser from commit
`5e90a5ffeb5e6413ec6dcdc0634637f6ea40544d`, stored in `legacy_parser.rs`.
It must fail the first semantic assertion, marked `NAMED_PROFILE_REGRESSION`,
which requires `gpt-70-astra` to beat the available legacy Sol model. Compile,
hosted infrastructure or unrelated failures do not count as detecting the bug.
The runner succeeds only if current production passes and this negative control
fails at that assertion.

The existing `verification/kani/` framework verifies a different, allocation-light
session policy. The **ranking** harness here is native finite exhaustive testing,
not Kani or SMT verification. Production ranking uses allocated strings/vectors,
iterator chains and a mutex-backed normalization cache. No claim is made that
these ranking paths have been symbolically verified. The real production ranking
is retained rather than replaced with a toy allocation-free selector.

With `--kani`, separate symbolic proofs embed the exact production `version_cmp`
function and verify `version_kani.rs`:

* All pairs of two-component `u64` release vectors compare lexicographically,
  covering all `2^256` combinations of four components, not just small releases.
* All `u64` major/minor pairs compare `[major]` and `[major, minor]` as if missing
  components were zero, covering `2^128` combinations. Empty-vs-zero vectors are
  also checked.

Unwind bound 3 includes Kani's unwinding assertions, so insufficient loop bounds
are failures rather than silently discarded paths. These prove the comparison
primitive on those exact vector-length domains, not the full routing algorithm.
Kani logs and its exit code are retained alongside the native results. A failed
Kani run fails the checker.

A direct symbolic attempt on the production allocated GPT string parser was
killed for memory exhaustion on hosted builds after about 145 seconds, even with
one proof worker. That attempt is **not a successful proof**. Parser eligibility
is covered by the native exhaustive domain above instead, without solver stubs.

The property applies to automatic **provider-scoped fallback ranking** only.
Configured defaults, a valid current selection and activation-supplied selections
are intentionally preserved by other production branches and are not required to
track the newest model. Nor does this check prove that every startup caller uses
the scoped policy, that discovered catalogs are fresh/complete, or that unavailable
routes are removed correctly. Those require caller/integration tests.
