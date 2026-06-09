# Prefect — Declarative Workflow Patterns for CarpAI
Source: PrefectHQ/prefect
License: Apache 2.0
Adapted: 2026-06-09

## Key Patterns Absorbed

### 1. Declarative Workflow DAG
```
Prefect: @task → @flow → schedule → retry on failure
CarpAI: delivery_pipeline.rs → phase-based execution
```

### 2. Workflow Visualization (v2.0 Plane Integration)
```
Task DAG → Plane Kanban Board
  ├── Backlog    → Prefect: pending tasks
  ├── In Progress → Prefect: running flow
  ├── Review     → Prefect: flow completion check
  └── Done       → Prefect: flow success
```

### 3. Retry & Error Handling
```
Prefect: max_retries=3, retry_delay=60s
CarpAI: ExperimentLoop retry + circuit_breaker.rs
```

### 4. Scheduled Pipeline (For Cron Jobs)
```
Prefect: @schedule(cron="0 9 * * 1-5") → morning daily build
CarpAI: v2.0 scheduled agent tasks via Gitea Actions
```

## CarpAI Delivery Pipeline ↔ Prefect Mapping

| Prefect Concept | CarpAI Equivalent |
|----------------|-------------------|
| Task | Step in delivery_pipeline.rs |
| Flow | Pipeline phase |
| Schedule | CI/CD trigger (Gitea Webhook) |
| Retry | ExperimentLoop retry_count |
| Dashboard | v2.0 Plane Kanban |
