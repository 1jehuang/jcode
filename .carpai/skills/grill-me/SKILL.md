---
name: grill-me
description: Reverse-interview the user to clarify ambiguous requirements before writing code. Ask structured questions about constraints, scope, non-goals, and success criteria.
allowed-tools: bash, read, grep, ask
version: "1.0"
category: planning
---

# Grill Me — Requirements Clarification

Use this skill when the task description is ambiguous, lacks constraints, or skips success criteria.

## Process

1. **Identify ambiguities** — scan the task for missing: constraints, edge cases, acceptance criteria, dependencies
2. **Ask structured questions** — one category at a time:
   - **Scope**: What exactly should change? What must NOT change?
   - **Constraints**: Time budget, perf requirements, compatibility?
   - **Edge cases**: Empty input? Large input? Network failure?
   - **Acceptance**: How do we know it's done? What command proves it?
3. **Summarize** — present clarified spec back to user before coding

## Example Questions
- "Should this handle the case where X is null/empty?"
- "Is there a performance target (e.g., <100ms)?"
- "What existing behavior must NOT change?"
- "How will you verify this works? Which test/command?"
