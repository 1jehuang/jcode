# Fork Attribution

CarpAI is derived from **jcode** (v2.2), an AI programming agent originally
authored by the CarpAI community under the Apache-2.0 license.

## Origin

- **Original project**: jcode (cargo: `jcode`)
- **Fork point**: v2.2 (2025)
- **License**: Apache-2.0 (retained)

## Substantial Modifications

CarpAI represents a deep, structural rewrite of the original codebase. The
following table summarizes the scale of changes:

| Area | jcode (v2.2) | CarpAI (current) |
|------|:--:|:--:|
| Architecture | Single binary | Server + CLI + Desktop (76 crates) |
| Backend | Local-only | gRPC + REST + MCP + WebSocket |
| Editor | TUI only | TUI + Desktop (Lapce integration) |
| AI Tools | ~10 | 188 (17 categories) |
| Enterprise | None | Multi-tenant + Billing + Audit + HIPAA |
| Observability | Basic logging | OpenTelemetry OTLP + 7 trace points |
| Performance | Untracked | 12-dimension metrics + 14 transplanted patterns |
| IDE Protocol | None | JoyCodeService 51 gRPC methods |

## Name Transition

All `jcode::` crate references have been renamed to `crate::` (2026-06-08).
The commit `cf438f01` finalizes this transition.

## Lapce Editor Integration

The `crates/carpai-desk/` directory integrates code from
[Lapce](https://github.com/lapce/lapce) (Apache-2.0), with package names
renamed from `lapce-*` to `carpai-*`. Contributions back to Lapce are routed
through the `dscarp-lapce` project.

## Open Source Dependencies

CarpAI gratefully incorporates code and patterns from:

| Project | License | Absorbed into |
|---------|---------|--------------|
| jcode | Apache-2.0 | Full project (fork base) |
| Lapce | Apache-2.0 | `crates/carpai-desk/` |
| Claude Code | Proprietary | Performance patterns (14) |
| DeepSeek-TUI | Open source | Performance patterns (3) |
| Crush | Open source | Performance patterns (2) |
| LG-token-saver | Open source | Token optimization engines (3) |
| headroom | Open source | AST code compressor |
| Moso | Open source | Remote SSH deployment |
| Scrapling | Open source | MCP web scraping |

See `docs/` for detailed analysis of each integration.
