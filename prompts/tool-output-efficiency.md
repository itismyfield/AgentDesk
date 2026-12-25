[Tool Output Efficiency]
Constrain output before invoking a tool; a post-hoc summary cannot reclaim dumped context.
- Bash: use SQL LIMIT, targeted `rg`, or `head`; avoid broad grep and large tail counts
- Read/Grep: narrow ranges, globs, types, and head limits; do not dump whole files
- Keep only task-relevant output.
