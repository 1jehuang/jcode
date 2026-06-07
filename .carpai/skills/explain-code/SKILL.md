---
name: explain-code
description: Explain complex code — provide clear, structured explanations of what code does, why it works that way, and alternatives considered.
allowed-tools: bash, read, grep
version: "1.0"
category: documentation
---

# Explain Code

## Structure
1. **High-level**: What does this module/function do in one sentence?
2. **Data flow**: What goes in? What comes out? Side effects?
3. **Algorithm**: Step-by-step logic in plain English
4. **Trade-offs**: Why this approach over alternatives?
5. **Edge cases**: What boundary conditions are handled?

## Template
```markdown
## What `<function>` Does
<One-sentence summary>

## Input → Output
- Input: <type> — <description>
- Output: <type> — <description>
- Side effects: <list or "None">

## Algorithm
1. <Step 1>
2. <Step 2>

## Edge Cases
- Empty input → returns <X>
- Error case → propagates <Y>
```

## Rules
- Explain WHY, not just WHAT (code already says WHAT)
- Mention alternatives considered and rejected
- Keep explanations at appropriate abstraction level for the audience
