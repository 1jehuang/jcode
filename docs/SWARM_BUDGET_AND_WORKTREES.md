# Swarm Budget Caps & Git-Worktree Isolation

## Session & Swarm Budget Caps

Pass `--max-tokens <TOKENS>` and/or `--max-cost-usd <USD>` to enforce a hard usage ceiling on interactive or autonomous swarm runs:

```sh
jcode --max-tokens 200000 --max-cost-usd 2.00 run "Compare three model architectures"
```

`jcode-swarm-core::BudgetTracker` tracks cumulative input/output tokens and estimated USD cost across turns and workers, emitting `BudgetStatus::Warning` at 80% (configurable via `warn_at_fraction`) and `BudgetStatus::Exceeded` at 100% so the harness stops cleanly with a summary instead of draining quota.

## Git-Worktree Isolation for Parallel Workers

`jcode-swarm-core::WorktreeIsolation::Worktree` + `WorktreeSpec` allocate deterministic, path-traversal-safe linked worktrees under:

```text
<repo_root>/.jcode-worktrees/<swarm_id>/<member_name>
```

on branch `jcode-swarm/<swarm_id>/<member_name>`, allowing parallel workers to test competing code or research hypotheses in the same repository without colliding on the coordinator's working tree, and cleanly removing the worktree and temporary branch on teardown.
