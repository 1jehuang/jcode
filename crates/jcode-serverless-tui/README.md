# Dashboard binary updates

On Linux, the interactive dashboard checks its launch path once per second. Install a complete executable by atomic rename, or atomically retarget its launcher symlink. Updating a gateway or changing a timestamp does not restart the dashboard. Do not overwrite a running executable in place.

On replacement the dashboard leaves raw mode and the alternate screen, then executes the new image in the same PID and terminal with the original arguments and environment. Card focus, selected tabs, cursors and zoom are carried across. A missing path is ignored. If exec fails, the old dashboard resumes and will not retry that inode. Install another replacement to retry. Dump mode and non-Linux systems do not watch for updates.

## Historical billing in Runtime → Cost

To opt into Cost Explorer API requests (standard API charges may apply), set all four `JCODE_SERVERLESS_BILLING_` environment variables: `ACCOUNT` (12-digit linked account), `TAG_KEY` and `TAG_VALUE` (exact, case-sensitive, unique deployment allocation tag), and `START` (known service inception, `YYYY-MM-DD`). The dashboard uses existing AWS CLI credentials and `ce:GetCostAndUsage`. It never enables billing features or retries without filters.

The actual subtotal spans consecutive non-estimated reporting periods from START. Trailing provisional periods are shown separately, never as billed. The end date is exclusive in UTC. Missing access, a missing monthly tag group, incomplete coverage or unavailable retention yields no total. Even a complete report only includes allocated costs: tags must have been active and applied throughout the deployment. Missing or reused tags, shared resources, credits and untagged charges can prevent reconciliation to an invoice. No infrastructure-wide lifetime amount is inferred. Results and failures are cached for 24 hours per interactive process. Restarting a configured dashboard requests fresh data. Demo and dump make no billing calls.
