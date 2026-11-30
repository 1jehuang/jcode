# Local artifact prerequisite AL

Purpose: record the implemented phase06 local object service and its qualification evidence. Outbound: `crates/jcode-base/src/artifacts/`, existing `side_panel.rs` and `applets.rs` adapters, phase06 plan and connected-services research. Inbound: root implementation tracking and architecture ownership review.

## Scope and behavior

AL is an explicit synchronous local filesystem service in the existing base crate. It adds no crate, dependency, hosted endpoint or account. `Repository::open` receives a caller-selected path and never resolves normal settings, history or credentials. Local enrolment creates an opaque random principal and secret. Authentication checks the repository's stored secret digest before producing a non-deserializable principal handle. Hosts must protect enrolment, source-session access and retained local credentials. These local principals are not Jcode hosted accounts. Async hosts must use `spawn_blocking` for these filesystem calls. Lock contention returns an immediate retryable Busy error.

Blobs are bounded immutable SHA-256 objects. Upload grants bind staged content to the authenticated local owner, so digest knowledge alone cannot adopt or read another owner's bytes. Every read is bound to an owned revision. Revision manifests include schema, object, owner, parent, title, kind, MIME, sizes, content/asset digests and optional legacy display identity. Mutation requires an exact expected head and operation ID. The durable receipt binds owner, operation and the serialized complete request. Repeating the same request returns its committed receipt, while changed payload reuse fails.

Files are finalized and synced before the single atomic index replacement commits the immutable revision, CAS head and receipt together. Unix parent directories are synced as well. Startup validates the durable index, digest identities, parent owner/object relationships, heads, receipts and all referenced bytes. Corruption fails visibly. Uncommitted temporary files and finalized orphan bytes do not advance the head. Explicit recovery inventories verified revisions and conservatively reclaims only aged unreferenced blobs after 24 hours, retaining every revision and durable staging grant. No automatic startup migration or deletion occurs. Windows directory durability and hostile concurrent local filesystem mutation need further platform qualification.

Bundles are bounded directory manifests containing only a manifest and flat digest-named blobs. Import validates schema, kind/MIME, metadata sizes, asset count, aggregate size, names, exact members, regular files, leaf symlinks, digests and byte counts before staging anything at the destination. Imports create local owner mutations and exclude grants. Bundle validation is not a claim of containment against a hostile process replacing ancestor directories concurrently.

Explicit existing `side_panel::import_artifact` and `applets::import_artifact` callers snapshot actual persisted legacy state. They preserve source files, indexes, instance IDs and `side-panel://` / `applet://` compatibility identities. Linked panel materialization requires an explicit caller choice. No migration runs on startup. The panel module was fully read at 576 lines and retained because the authorized change is a narrow adapter, while all artifact enforcement lives in cohesive modules below 500 lines.

## Qualification status

New isolated fixtures cover an eight-writer real filesystem CAS race, immutable old revision reads, receipt replay and payload mismatch, wrong-owner metadata/blob/adoption denial, wrong authentication, cross-repository handles, missing/modified bytes, bounded payloads, restart with incomplete files, corrupt indexes, wrong-object heads and cross-owner parents, Busy admission, recovery retention, bundle round trip and malicious members/symlinks/traversal. A real caller workflow creates legacy panels/applets in an isolated temporary JCODE_HOME, invokes the existing adapters, and verifies the originals and compatibility identities survive.

`cargo test --locked -p jcode-base --lib artifacts::` passed on 2026-11-30 with 13 tests and zero failures, against the actual base service and legacy adapters. `rustfmt` and scoped whitespace checks passed. Root owns `base/lib.rs`, all manifests and staging/commits/pushes. Architecture metadata is coordinated with bat. Platform qualification and the complete phase06 remain open.

## Remaining phase06 work

Full06 remains open. Hosted tenant storage, deployed authentication, upload finalization, publication/sharing/revocation, consent, gallery, sandboxed runtime, connectors, authoring experiences, retention/deletion and all-client adoption remain essential implementation and qualification work. Local storage and viewer identities are never presented as hosted publication.
