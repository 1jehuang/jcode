# Odysseus — Self-Hosted AI Workspace Patterns
Source: pewdiepie-archdaemon/odysseus (56K stars)
License: MIT
Adapted: 2026-06-09

## Key Patterns Absorbed for CarpAI

### 1. Local-First Architecture
- All tools run on local hardware
- Zero data leaves the machine unless explicitly configured
- Model management: download, switch, and manage models locally

### 2. Integrated Workspace
- Chat + Agent + Model Management in unified interface
- Email (IMAP) + Calendar integration
- File management with upload/download
- Web research agent

### 3. CarpAI Equivalents
| Odysseus Feature | CarpAI Equivalent |
|----------------|-------------------|
| Local model management | `llama.cpp` integration via CLI |
| Email/Calendar | GWS MCP (googleworkspace) |
| Web research | CarpAI browser MCP tools |
| File management | CarpAI filesystem tools |
| Chat UI | CarpAI-desk (Lapce) |
| Agent orchestration | CarpAI ExperimentLoop |

### 4. Privacy Commitment
- All processing local by default
- No telemetry, no cloud dependency
- Optional cloud models via user-configurable API keys
