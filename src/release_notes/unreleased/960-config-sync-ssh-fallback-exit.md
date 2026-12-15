fix(remote): fall back to atomic SSH stdin piping when `rsync` is unavailable during config sync, report real failure causes, and exit non-zero from `croft sync-config` on failure (#960).
