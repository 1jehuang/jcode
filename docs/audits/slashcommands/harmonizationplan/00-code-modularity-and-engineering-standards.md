# Phase 00: code modularity and engineering standards

Execution mode: parallel horizontal track
Depends on: immutable source baseline and ownership allocation
Produces: complete first-party code inventory, reviewed extraction ledger, verified module headers and dependency graph, mandatory CI gates

Start this track alongside domain phases 01 through 08. It owns engineering tooling and repository-wide files not assigned to a domain. Each domain owns its own extracted modules, purpose headers and consumer metadata. Shared-file changes require one named integrator. This horizontal track is complete only when all first-party code is covered, not merely newly added command files.

## Verified starting point

The child [command-kernel report](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/command-kernel.md:183) records the actual checks and the [tracked code inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/code-file-inventory.json:1). At baseline `27477f0df78190e50b3f2d737e7c6fec90495321`, the lexical inventory contains 3,040 code candidates and 829 files above 500 physical lines. The counts include vendor, test and generated candidates. Those flags are lexical observations, not proof of ownership or permission to skip files.

Existing [production size checking](/Users/siavash/Projects/jcode/scripts/check_code_size_budget.py:1) uses a 1,200-line ratchet for Rust production files. A [separate test-size check](/Users/siavash/Projects/jcode/scripts/check_test_size_budget.py:1) covers its own Rust predicate and baseline. Neither implements the requested 500-line review for all first-party languages. The [dependency check](/Users/siavash/Projects/jcode/scripts/check_dependency_boundaries.py:1), [module declaration check](/Users/siavash/Projects/jcode/scripts/check_module_files.py:1), and [root-crate analysis](/Users/siavash/Projects/jcode/scripts/analyze_root_crate.py:1) supply useful foundations with narrower coverage. [CI](/Users/siavash/Projects/jcode/.github/workflows/ci.yml:69) already invokes several guardrails. Reuse and extend these capabilities through one shared manifest rather than adding contradictory independent classifications.

The child verified no product-source diff between the audit source `005fcbb160` and planning baseline `27477f0df7`. Recompute the inventory at implementation start and after extraction. Do not carry these counts forward as a measurement of a changed checkout.

## Complete inventory and ownership

1. Enumerate every tracked file in this repository and every companion/service repository delivered by the program. Classify code, tests, fixtures, generated sources, generators, build scripts, schemas, SQL, embedded executable templates and vendored code. Confirm languages that the initial extension list did not cover. Unknown classification is a failing inventory state.
2. Record path, repository/build identity, language, physical line count, owner, module role, direct dependencies, inbound consumers, dynamic registrations, public API, tests and first-comment/header status. Include files under 500 lines, since header and reuse requirements apply to them too.
3. Assign domain corridor files to phases 01 through 08 using verified child paths and actual ownership. Assign residual files to crate/language cohorts under phase 00. A domain owner supplies a full path closure for its operation. A mechanical inventory is not a semantic call-graph proof.
4. Preserve upstream attribution and generated provenance. Vendor code receives an explicit upstream policy and local adapter boundary instead of mass edits that would break upstream maintenance. First-party maintained forks and patches remain owned first-party work. First-party generated outputs obtain the required header from their generator. An explicit classification is required for every case, not a blanket exclusion.
5. Include test and tooling code in the same purpose/dependency standards. Split large scenario files by behavior and share coherent fixtures. Do not move a production monolith into a giant test helper or generated string to evade the limit.

The execution ledger is machine-readable, versioned and generated deterministically. Each >500-line file has one assessment owner and one final disposition. New files cannot inherit an unrelated legacy exception.

## Required top-of-file comments

Every first-party code file starts with a language-appropriate comment after only mandatory shebang, encoding declaration or license material. Keep legal notices intact. The comment states the file's concrete functionality and invariants, then a direct outbound tree of all modules/files it uses. Reusable or extracted files also show the inbound tree of consuming files. Public facades and their consumers are part of this graph.

The tree represents direct dependencies, not an infinitely expanded transitive call graph. Internal dependencies use actual repository paths. Group external dependencies by package/module and identify runtime, build and test usage. Dynamic plugin registrations, `include!`, macro-generated dependencies, conditional compilation and host/service boundaries use explicit typed manifest edges with provenance. A missing static edge is not proof of no runtime dependency.

Example of a proposed reusable Rust module header:

```rust
//! Purpose: validate a session mutation against its expected revision before persistence.
//! Invariants: one state owner commits the mutation; callers receive a receipt after commit.
//!
//! Outbound module/file tree:
//! session/mutation.rs
//! ├── session/revision.rs
//! ├── session/store_port.rs
//! └── jcode-protocol::command::result
//!
//! Inbound consuming file tree:
//! session/mutation.rs
//! ├── session/clear.rs
//! ├── session/rename.rs
//! └── session/checkpoint.rs
//!
//! Graph source: architecture/module-ownership.json, node session-mutation.
```

The paths are examples of proposed roles, not claims that those modules exist now. Generate the trees from reviewed metadata and code evidence. Humans own the purpose/invariants text. CI verifies paths and edge freshness. Do not regenerate a purpose sentence from a filename and call it documentation. Leaf/entry files explicitly show `none` or their actual external consumers rather than inventing a parent. A reusable module with a dynamic consumer names the registration/adapter and evidence source.

## The 500-line extraction rule

Count physical lines in source bytes with one documented algorithm, including blank lines, comments and inline tests. A final unterminated line counts once. Do not use wrapping, semicolon packing or stripping comments to make a file appear smaller. The checked language inventory determines which files count as code.

For each file above 500 lines, the owning parent assigns a child to trace its responsibilities, callers, shared state, dependency direction, tests and error behavior. The parent synthesizes a concrete extraction assessment. At minimum it records:

- Cohesive responsibilities and reasons they belong together, with complete caller-to-effect paths for the affected operation.
- Pure reusable logic versus side-effect orchestration, data/authority ownership, public interfaces and dependencies.
- Proposed destination modules, actual inbound consumers, header trees, line budgets and crate placement.
- Behavior-preservation and integration checks, migration steps, discarded duplicate implementations and rollback boundary.
- An extraction decision for each responsibility. If a file must remain above 500 lines, a reviewed reason explains why the proposed alternatives harm cohesion or correctness, with a bounded exception and re-review trigger.

Prefer modules at most 500 physical lines. A large file is a trigger for assessment and coherent extraction, not an instruction to cut at line 500. Keep one owner for mutable state, policy admission, storage commit and external effects. Reuse existing small modules where they implement the right contract. Avoid broad utility modules, transport-coupled domain services, repeated parsers and facade-only wrappers around unchanged duplicate logic.

All 829 initially oversized candidates must be classified and, for first-party files, assessed before release. Domain reports supply detailed seed ledgers, while residual crate owners complete the rest. Existing 1,200-line ratchets stay in place during transition. The final gate checks that no first-party >500 file is unreviewed and no exception contradicts the requirement for modular reuse. There is no permanent legacy exemption.

## Tooling modules and dependency policy

Extend the existing scripts through small shared modules. Proposed responsibilities are:

```text
scripts/architecture/
├── inventory.py              tracked-file discovery and explicit classification
├── physical_lines.py         one line-count algorithm and language scope
├── manifest.py               versioned owners, roles, graph and exception schema
├── rust_edges.py             mod/use/include and Cargo evidence
├── language_edges.py         supported non-Rust dependency extractors
├── graph.py                  direct/reverse edges, SCC and layering checks
├── headers.py                parse/render/verify purpose and module trees
├── extraction_ledger.py      >500 review decisions and invalidation
├── report.py                 deterministic CI and human reports
└── tests/                    independent parser/graph/fixture cases
architecture/
├── module-ownership.json
├── extraction-decisions.json
└── dependency-boundaries.json
```

Finalize exact placement after checking existing imports and runtime costs. The proposal does not require a new crate or framework. Tool files also obey the header and 500-line rules. Reuse deterministic file discovery, counting and schema loading across size, header, graph and ownership checks. Remove superseded duplicate classifiers only after parity fixtures pass.

Use Cargo metadata for package edges, language-aware static analysis where available, explicit manifests for unresolved dynamic/conditional edges and runtime trace evidence for high-risk paths. Record uncertainty. A regex match is a candidate edge, not a proven call. Check strongly connected components, forbidden layering, accidental UI/transport dependencies in domain/value packages, duplicate services and unreachable/orphan owned modules. The current availability of `cargo-deny`, `jq` and existing Python tools is child-verified. Do not require unavailable tooling or silently install it as a planning prerequisite.

## Parallel execution and handoffs

Independent cohorts can inventory/classify/header-review separate crates and languages concurrently. Parent agents own complete cohesive extractions, and child agents supply bounded research to them. Only the designated metadata-tool owner edits the graph/schema/checker core. Only the integration owner edits workspace manifests, shared protocol and common CI files during a scheduled handoff.

Milestones:

| Milestone | Delivery | Consumers |
| --- | --- | --- |
| M0 | Complete classified file/owner inventory and graph schema | All domain parents and qualification |
| M1 | Header/tree and physical-line/extraction checks passing on fixtures | Domain implementation lanes |
| M2 | Domain and residual first-party remediation complete, all >500 decisions closed | Phase 09 contract freeze |
| M3 | Integrated repository and companion/service graph/header checks match final source | Phases 10 through 12 |

M0/M1 are independent preparation and tooling. Domain implementation need not wait for unrelated residual crate refactoring, but it cannot introduce undocumented dependencies or new unreviewed oversized files. Phase 09 waits for M2, and release waits for M3.

## Acceptance and exit gate

Test fresh and incremental inventory, renamed/deleted modules, conditional imports, aliases, macro/include boundaries, generated outputs, external packages, test-only edges, dynamic registration, cycles and stale reverse trees. A renamed consumer must fail its old inbound tree until metadata is regenerated and reviewed. A purpose header with a missing dependency fails even if it has the right section labels.

Measure tool time and memory on the full inventory. The incremental check must use a valid dependency impact set, while full release checks always cover all first-party files. Every exception has a named owner, reason, exact path/hash scope and expiration or structural-change trigger. No skip flag silently converts an unknown file into vendor/generated status.

Exit requires complete ownership, all first-party purpose headers and outbound trees, all reusable/extracted inbound trees, zero unreviewed >500 files, reviewed cohesive extraction, acyclic checked layering, no duplicate effect/service implementations, passing behavior/integration checks and equivalent evidence from delivered companion/service repositories. This is engineering completion required for the full product, not a follow-up cleanup project.
