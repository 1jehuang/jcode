# `/wellbeing`

Claude commands: /wellbeing, /breaks, /break-reminder, /downtime

Parity: conditional

Claude registers the UI object at byte offset **320246686** with all three aliases, immediate presentation and Ink requirements. Its description offers optional break reminders and quiet-hours nudges, but `isEnabled:()=>!1` disables it in this exact build. See [registry evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json). There is no runtime evidence of reminder delivery.

None of these spellings appeared in the bounded Jcode registry/dispatcher search. The [public/hidden command definitions](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs) do not establish a break-reminder feature.

Treat this as an optional product idea, not a compatibility requirement for active Claude behavior. Acceptance would cover opt-in state, time-zone and quiet-hour boundaries, reminder dismissal, idle sessions and persistence scope. Confidence is high for the disabled registry member and bounded missing-name search, low for the dormant feature's implementation. No reminder settings changed.
