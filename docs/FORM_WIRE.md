# Form wire v1

Form changes how an authenticated connection carries work. It does not replace
TLS, grants, device consent, the turn ledger, worker scope or account checks.
There is no extra negotiation request. Do not resend a mutation, reinterpret a
partial frame in the other encoding, or infer authority from a capability.

## Interoperability

Each frame starts with a tag byte and an unsigned four-byte big-endian payload
length. The length excludes the header. Check the tag's channel, length rule
and local limit **before** reading the payload. No scanning for delimiters or
resynchronization after an error. The [Form program](../crates/jcode-form-wire/form/Wire.form)
is the numeric registry. Unrecognized tag values are not v1 extensions.

* **Turns.** Send both `X-Jcode-Stream-Turn: 1` and
  `X-Jcode-Turn-Wire: form.v1`. Mobile checks `wire.turn.v1` in health first.
  Only HTTP 200 with `application/vnd.jcode.turn.v1` selects Form. A gateway
  may still answer with SSE. Admission failures remain ordinary HTTP errors.
  Frames are limited to 32 MiB of payload. The first update is immediate,
  subsequent bursts batch for 8 ms, and a quiet connection sends an empty
  heartbeat every 15 seconds. SSE keeps its 30 ms window.
* **Workers.** Offer `wire.worker.v1` on the device or reverse worker upgrade.
  Switch only on a single `X-Jcode-Worker-Wire: form.v1` in the 101 reply.
  An absent acknowledgement selects JSON lines. For managed sandbox stdio,
  the first ordinary JSON environment probe and matching JSON answer carry
  `wire_form_v1` and `wire_form_v1_ack`. Preserve buffered bytes beyond the ACK.
  Unmanaged command workers stay on JSON. Reconnects negotiate independently.
  A socket forwarded to a previous turn owner stays on JSON because the
  affinity fingerprint does not contain a framing offer.
* **Initial Mobile attach.** Check health for `wire.attach.v1` and explicitly
  offer it in `X-Jcode-Capabilities` on a create or attach. Only an idle,
  same-provider session with a valid grant can get
  `application/vnd.jcode.attach.v1`: exactly Attached and Runtime frames,
  each containing the ordinary JSON response. The 250 ms budget, starting
  before the primary action, limits **only** the optional runtime read. On
  timeout send the original JSON reply. Mobile uses the second reply once,
  only for the immediate matching runtime check with unchanged grant and route,
  less than one second from submission. Otherwise read runtime info normally.
* **Active history.** On an authenticated Mobile continuity GET, send the
  known cursor and `X-Jcode-Phone-History-Prefix: v1:<length>:<digest>`.
  The digest is lowercase SHA-256 of five NUL-terminated UTF-8 fields
  (tenant, session, revision or empty, active turn, known cursor), followed
  by that many bytes of the projected JSON history value. The private proof
  shares at most 512 KiB and leaves at least 1 KiB for a changing tail. The
  gateway recomputes the projection, not a server-side cache. Only an exact
  match on a changed active view of at most 1 MiB can return
  `application/vnd.jcode.history.v1` with the echoed prefix. Reassemble
  Head + cached bytes + Suffix **before** JSON parsing, then validate scope,
  history offset and cursor. Prefix splits may fall inside UTF-8 sequences.
  Ordinary JSON, unchanged cursor and no-store semantics remain supported.

Turn Text advances one event and the UTF-8 text cursor. TextEvent and
Reasoning advance only the event cursor. Plain advances only text. Never
merge event counts. Mixed updates, counters, tool events, account changes
and recovery metadata use structured Progress. End contains an ASCII status,
a NUL and the unescaped UTF-8 response body. Do not settle until the entire
frame (or SSE blank line) arrives. Use the same authorized read-only result
lookup and the last complete offsets when the stream breaks.

Compact worker frames start with a big-endian u64 RPC ID. Controls carry
just the ID. Standard output, error and pure model deltas carry verbatim
UTF-8. A Call carries the JSON tuple of tool name, input, session, message,
tool call, working directory and terminal budget. A rich Receipt has a
four-byte attribute length, the JSON tuple of title, metadata, images and
error, then raw output. WorkerJson carries a complete existing JSON frame,
including its ID. The limit is 128 MiB including the frame header. The
existing per-connection request table still decides delivery and cancellation.

## Verification and measurements

Run `python3 -B crates/jcode-form-wire/form/extract.py` to check the pinned
Form proofs and compare the Rust lowering. Use `--write` only to regenerate
after a reviewed change. The proofs cover the symbolic five-octet round trip,
bounds, explicit opt-in and conditions for pairing and compact delivery.
They do not prove the HTTP, storage, credential or Rust implementations.
The opcode matrix and fragmented socket tests check those boundaries separately.

Controlled loopback, December 29, 2026. These are transport costs, **not**
phone timings, internet latency, provider time or production percentiles.

| Workload | Legacy | Form v1 |
| --- | ---: | ---: |
| Second delta after the first, median of 11 pairs | 31.112 ms | 9.097 ms |
| Two five-byte text deltas, response body | 168 B | 20 B |
| Changed active history, one response body | 66,147 B | 1,416 B |
| Worker tool receipt, median of 256 | 42.80 µs | 30.62 µs |
| Worker stdout, stderr and receipt, median of 256 | 56.39 µs | 39.56 µs |
| Prepared Mobile create to Connected, median of 9 pairs | 126.781 ms | 84.804 ms |

Both TCP peers disable Nagle in the timing comparisons. The stream test
makes the next delta ready immediately and holds completion until receipt.
The history test reconstructs the exact same active projection with a 64,741 B
prefix (105 B additional offer line, also echoed). Worker timing excludes 32
warmups, alternates order, and uses the real pumps with a synthetic tool.
The same 256 receipt RPCs transferred 225,658 versus 181,504 bytes, or
264,436 versus 195,328 with both chunks. Mobile adds 40 ms per foreground
response after identical preflight and verifies runtime validation before
Connected. The improvement there is one fewer round trip (three to two).

Reproduce from the matching checkout with hosted Rust:

```sh
justrust test --remote --locked -p jcode-form-wire -p jcode-serverless --lib -- --test-threads=4
justrust test --remote --locked -p jcode-app-core --lib -- serverless_client:: remote_exec::
justrust test --remote --locked -p jcode-serverless --lib -- --ignored --nocapture benchmark_form_stream
justrust test --remote --locked -p jcode-app-core -p jcode-serverless --lib -- --nocapture paired_tcp_worker_rpc authenticated_active_projection_round_trips_exactly
# From jcode-mobile, with jcode next to it:
justrust test --remote --locked -p jcode-mobile-core --lib -- --ignored --nocapture benchmark_direct_cloud_ready
```

## SSH guest control

The raw TCP timing above does **not** predict the full sandbox round trip.
On December 29, 2026, two pinned SSH connections to the same isolated Linux
guest used the same worker binary, Form stream monitor and tool registry. One
offered Form on the initial JSON probe, the other stayed on JSON. The test
checks both acknowledgements and identical read output. It alternates order
and excludes 16 warmups per side. Count both directions before SSH framing.

| 128 RPCs per side | JSON bytes | Form bytes | JSON median | Form median |
| --- | ---: | ---: | ---: | ---: |
| Environment ping | 7,260 | 3,328 | 2.135 ms | 2.126 ms |
| Read the same guest fixture | 1,010,048 | 930,432 | 2.128 ms | 2.140 ms |

This run saved bytes but showed **no meaningful median latency win** through
the guest. On its own, the pinned `form-tenant` monitor (`91797924e036`)
requests a 1 ms sleep after a sweep with unchanged cursors. With only
disposable pipes, 600 sequential 64-byte round trips had a 2.161 ms median.
Making both directions ready together took 1.077 ms. This is consistent with
the guest timing, not a bound or proof of a single cause. Keep the monitor,
host pin and authorization checks in place for both codecs.

With the [isolated guest fixture](SERVERLESS.md#sandbox-lifetime-and-acceptance-test)
and a reviewed, locally cached image containing a Form-capable worker:

```sh
justrust test --remote --locked --no-run -p jcode-app-core --lib
python3 -IB scripts/serverless/test_sandbox.py --guest ../solosystems-backend/infra/jcode-cloud/execution \
  --image "$LOCAL_GUEST_IMAGE" --binary "$APP_CORE_TEST_BINARY" --wire
```

Omit `--wire` for older guest images. The ordinary end-to-end test must pass
on either generation. Neither test contacts the production broker.
