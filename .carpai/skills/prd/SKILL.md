---
name: prd
description: Generate a Product Requirements Document from user description. Output structured PRD with user stories, acceptance criteria, and technical constraints.
allowed-tools: bash, read, write, grep
version: "1.0"
category: planning
---

# PRD — Product Requirements Document

## Template

```markdown
# PRD: <Feature Name>

## Problem Statement
<1-2 sentences on what problem this solves>

## User Stories
- As a <role>, I want <feature> so that <benefit>
- ...

## Acceptance Criteria
- [ ] Criterion 1 (verifiable)
- [ ] Criterion 2

## Technical Constraints
- Must not break: <existing features>
- Performance: <target>
- Dependencies: <list>

## Non-Goals
- <What we explicitly will NOT do>

## Implementation Plan
1. Step 1 -> verify with <command>
2. Step 2 -> verify with <command>
```

## Rules
- Every criterion must be verifiable with a command
- Every user story maps to ≥1 acceptance criterion
- Explicitly list non-goals to prevent scope creep
