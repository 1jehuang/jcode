<div align="center">

<p>
<a href="https://trendshift.io/repositories/25042?utm_source=repository-badge&amp;utm_medium=badge&amp;utm_campaign=badge-repository-25042" target="_blank" rel="noopener noreferrer"><img src="https://trendshift.io/api/badge/repositories/25042" alt="1jehuang/jcode | Trendshift" width="250" height="55"></a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/jcode-mark-dark.png">
  <img src="assets/brand/jcode-mark.png" alt="jcode drafted torus logo" width="160">
</picture>

# jcode

<p>
  <strong>High-performance coding agents.</strong><br>
  Run agents in parallel with one shared background process.
</p>

[![Last Commit](https://img.shields.io/github/last-commit/1jehuang/jcode/master?style=flat-square&logo=github)](https://github.com/1jehuang/jcode/commits/master)
[![GitHub Stars](https://img.shields.io/github/stars/1jehuang/jcode?style=flat-square&logo=github)](https://github.com/1jehuang/jcode/stargazers)
[![GitHub Downloads](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2F1jehuang%2Fjcode%2Fmaster%2Fdocs%2Fbadges%2Fdownloads.json&style=flat-square&logo=github)](https://github.com/1jehuang/jcode/releases)

[![Discord](https://img.shields.io/badge/Discord-Join%20Community-5865F2?style=flat-square&logo=discord&logoColor=white)](https://discord.gg/nBe9vGyK9a)
[![Y Combinator](https://img.shields.io/badge/Y%20Combinator-S26-F26625?style=flat-square&logo=ycombinator&logoColor=white)](https://www.ycombinator.com/companies/jcode)
[![X (Twitter)](https://img.shields.io/badge/follow-%401jehuang-000000?style=flat-square&logo=x&logoColor=white)](https://x.com/1jehuang)

</div>

<div align="center">

  <a href="https://github.com/1jehuang/jcode/releases/download/readme-assets/jcode-performance-demo-2026-10.mp4">
    <img src="https://github.com/1jehuang/jcode/releases/download/readme-assets/jcode-performance-demo-2026-10-30fps.webp" alt="jcode performance demonstration" width="900">
  </a>

  <p><em>jcode performance demonstration (1x speed)</em></p>

<a href="https://github.com/1jehuang/jcode/releases/download/readme-assets/jcode-yc-launch.mp4">
  <img src="https://github.com/1jehuang/jcode/releases/download/readme-assets/jcode-yc-launch.webp" alt="jcode YC launch video" width="800">
</a>

</div>

<div align="center">

## Installation

</div>

```bash
# macOS & Linux
curl -fsSL https://jcode.sh/install | bash
```

**Windows:** Open PowerShell (not Git Bash) and run:

```powershell
irm https://jcode.sh/install.ps1 | iex
jcode
```

The installer picks x64 or ARM64 automatically. You can use your existing terminal. See [Windows setup and troubleshooting](docs/WINDOWS.md) if `jcode` is not found.

Want to switch to prereleases (Linux x86_64) and live-update running sessions? Run:

```bash
curl -fsSL https://jcode.sh/install | bash -s -- --prerelease
```

Already on a recent build? You can also run `jcode update --prerelease` (or `/update prerelease` inside jcode), and switch back anytime with `jcode update --stable` (or `/update stable`). See [Update channels](docs/UPDATE_CHANNELS.md) and [Linux self-dev prereleases](RELEASING.md#linux-self-dev-prereleases).

**Video input:** Drop a clip into the terminal or run `jcode run --video clip.mp4 'What changes on screen?'`. GPT-6.3 Astra with an OpenAI API key can request frames and audio. A ChatGPT/Codex sign-in gets timestamped frames **without audio**. See [video attachments](docs/VIDEO_INPUT.md) for setup, other models and limits.

<div align="center">

## Benches

</div>

### RAM per additional session

Ten headless sessions used **62.02 MiB total** in our five-turn scripted test on December 20, 2026. The median cost per additional session fell from 1.41 MiB to **0.67 MiB**.

| Workload | Total, 1 session | Total, 10 sessions | Extra, before | Extra, after |
|:--|--:|--:|--:|--:|
| Headless, five turns | 56.09 MiB | 62.02 MiB | 1.41 MiB | **0.67 MiB** |
| Local terminal, five turns | 94.25 MiB | 159.09 MiB | 8.89 MiB | **7.21 MiB** |
| Fresh local terminal | 86.12 MiB | 145.01 MiB | 7.49 MiB | **6.55 MiB** |
| Fresh serverless terminal | 84.00 MiB | 148.90 MiB | 8.01 MiB | **7.19 MiB** |

Both totals are for the optimized build and include its shared daemon. Each value is the median of five runs on Linux. “Extra” is **(PSS for 10 − PSS for 1) ÷ 9** per run, where PSS is proportional set size.

Five-turn sessions used scripted model replies and real tools. Fresh terminals accepted input but ran no turns. Serverless counts client-side memory only.

[Method and reproduction steps](docs/benchmarks/session-pss-2026-12-20.md) · [Raw measurements (KiB)](docs/benchmarks/session-pss-2026-12-20.csv) · [Chart](https://jcode.sh/#benchmarks)

<details>
<summary>October 21, 2026 snapshot: comparison with other tools</summary>

The earlier headless comparison used live models. The scripted December test compared two jcode builds only.

#### Headless RAM

| Tool | First session | Each additional session | Comparison (additional) |
|---|---|---|---|
| **jcode** | **71.3 MB** | **~3.3 MB** | baseline |
| **OpenCode** | 637.1 MB | ~5.9 MB | **1.8× more RAM** |
| **pi** | 84.0 MB | ~79.6 MB | **24.1× more RAM** |
| **Claude Code** | 272.9 MB | ~169.3 MB | **51.3× more RAM** |
| **Codex CLI** | 398.6 MB | ~194.1 MB | **58.8× more RAM** |

[Original headless benchmark](https://github.com/1jehuang/jcode/blob/e168c36cd92d9eadee3cd5386392920a1f393e49/scripts/bench_headless_memory.py).

#### Time to first input

Time until typed text appears on screen, across 10 interactive launches.

| Tool | Time to first input | Comparison |
|---|---|---|
| **jcode** | **19.1 ms** | baseline |
| **pi** | 596.4 ms | **31.2× slower** |
| **Codex CLI** | 905.8 ms | **47.4× slower** |
| **OpenCode** | 1047.9 ms | **54.9× slower** |
| **Claude Code** | 3512.8 ms | **183.9× slower** |

</details>

<div align="center">

## Screenshots

[Browse the interactive gallery on jcode.sh](https://jcode.sh/#screenshots).

<table>
  <tr>
    <td align="center"><a href="https://jcode.sh/screenshots/inline-image-rendering.webp"><img src="https://jcode.sh/screenshots/thumbs/inline-image-rendering.webp" alt="Jcode rendering screenshots inline after reading image files" width="440" /></a><br>Inline images</td>
    <td align="center"><a href="https://jcode.sh/screenshots/resume-menu.webp"><img src="https://jcode.sh/screenshots/thumbs/resume-menu.webp" alt="Jcode resume menu with a session list and preview" width="440" /></a><br>Resume menu</td>
  </tr>
  <tr>
    <td align="center"><a href="https://jcode.sh/screenshots/latex-math-rendering.webp"><img src="https://jcode.sh/screenshots/thumbs/latex-math-rendering.webp" alt="Jcode rendering LaTeX mathematics inline" width="440" /></a><br>Inline LaTeX</td>
    <td align="center"><a href="https://jcode.sh/screenshots/cache-cold-notification.webp"><img src="https://jcode.sh/screenshots/thumbs/cache-cold-notification.webp" alt="Jcode warning that the prompt cache went cold" width="440" /></a><br>Cache cold notification</td>
  </tr>
</table>

</div>

## Swarm

Spawn two or more agents in the same repo, and they will automatically be managed by the server to allow native collaboration. When agent A edits a file that agent B has read (code shifting under its feet), the server notifies agent B. Agent B can ignore it if it is not relevant, or it can check the diff to make sure that it doesn't conflict. Each agent has messaging abilities, capable of DMing just one agent, broadcasting to all other agents hosted by the server, or just agents working in that repo. This allows you to spawn multiple sessions in the same repo, and have all conflicts automatically resolved.

Agents are also able to spawn their own swarms autonomously. They have a swarm tool which allows them to spawn in their own teamates to accomplish tasks in parallel. Doing so turns the main agent into a coordinator and the spawned agents into workers. Groups of agents, their messaging channels, their completion statuses, etc are all automatically managed. This can be done headlessly or headed.


## OAuth and Providers

Supports a [wide range of providers](https://jcode.sh/docs#providers), including Claude OAuth and OpenAI Codex OAuth.

## Customizability / Self-Dev

Jcode is inventing a new form of customizability. One that doesn't limit you to what a plugin or extension can do. Tell your jcode agent to enter self dev mode, and it will start modifying its own source code. Jcode is optimized to iterate on itself. There is significant infrastructure around self development, which allows it to edit, build, and test its own source code, then reload its own binary and continue work in your (potentially many) sessions, fully automatically.


<!-- Add self-dev demo thumbnail/video and fuller writeup here. -->

## Other

- [Token optimization](docs/HARNESS.md#token-optimization)
- [KV cache](docs/HARNESS.md#kv-cache)
- [Hill-climbable measurements](docs/HARNESS.md#hill-climbable-measurements)
- [Independent beginner guide](https://learnjcode.org) (community-maintained)
