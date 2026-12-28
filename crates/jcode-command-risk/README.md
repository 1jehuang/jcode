# Bash command reflection

Jcode normally asks the model to justify a potentially destructive Bash command
before running it. An unresolved redirection such as `> "$d/$f"` can trigger
this check even when the script assigns `d` to a scratch directory. The check
does not mean a file has been deleted. Prefer a direct scratch path with a
literal filename, such as `> "$JCODE_SCRATCH_DIR/report.txt"`.

To skip justification prompts for a trusted run, start the process that hosts
the Bash tool with `JCODE_DISABLE_BASH_REFLECTION=1 jcode`. If using a persistent
server, set the variable when starting that server, not just its client. This
applies to all Bash commands it handles, including potentially destructive ones
with unknown targets. Restart without the variable to restore the default.
Commands classified as catastrophic remain blocked. This option does not change
provider retries or gateway behavior.
