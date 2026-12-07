# Dashboard binary updates

On Linux, the interactive dashboard checks its launch path once per second. Install a complete executable by atomic rename, or atomically retarget its launcher symlink. Updating a gateway or changing a timestamp does not restart the dashboard. Do not overwrite a running executable in place.

On replacement the dashboard leaves raw mode and the alternate screen, then executes the new image in the same PID and terminal with the original arguments and environment. Focus, tabs, row cursors and zoom are carried across. A missing path is ignored. If exec fails, the old dashboard resumes and will not retry that inode. Install another replacement to retry. Dump mode and non-Linux systems do not watch for updates.
