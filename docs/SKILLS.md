# Using skills in jcode

A skill is a Markdown file containing instructions you can bring into a
conversation when you need them. You can create your own, reuse them across
projects, or install skills recommended by jcode.

## Create your first skill

From your project directory, create `.jcode/skills/review-notes/SKILL.md`
with this content:

```markdown
---
name: review-notes
description: Summarize review findings
---

Report findings grouped by severity.
```

The `name` determines the slash command. The description is shown in the
skill list. Everything after the second `---` is the instruction content.

For use in a single project, keep skills in `.jcode/skills/<name>/SKILL.md`
under that project. For use across projects, put them in
`~/.jcode/skills/<name>/SKILL.md` instead. Project-local skills take
precedence over global skills with the same name.

## Activate a skill

In the terminal UI, with the project as your session's working directory:

1. Type `/skills` and press Enter. Find `/review-notes` under the loaded
   skills. Recommended skills are listed separately, with an installation
   status.
2. Type `/review-notes` and press Enter. You should see an activation notice.
   This selects the skill and adds its instructions to the conversation;
   it does not start a model turn by itself.
3. Type your task and press Enter as usual. You can also combine activation
   and a task in one input, such as `/review-notes Review the changes in this
   branch`.

Run `/skills` again to see the `(active)` marker next to the currently
selected skill. The marker tells you which skill is selected, not whether
the model has followed every instruction in it.

## Change or stop using a skill

Activating a different skill changes the currently selected skill and adds
its instructions. The preceding conversation (including instructions from
earlier skill activations) is still context that the model may see. Switching
skills does not erase that context.

There is no separate skill deactivation slash command. Start a new session
when you need a conversation without a previously activated skill's
instructions. You do not need to uninstall or delete the skill file to do
this.

## When the skill list is missing an entry

- Check the session working directory, the `SKILL.md` filename, and the
  `name` and `description` frontmatter fields.
- Run `/skills` again to refresh discovery after adding files. An endorsed
  skill marked as not installed is a recommendation, not a loaded skill.
- `skill_manage` is a model-callable tool for loading, listing, reading and
  reloading skills, not a command to type into the terminal UI. If you type
  its name as ordinary chat input, jcode sends that input to the model.
  Use `/skills` and the individual skill's slash command for the interactive
  workflow above.
