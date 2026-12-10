fix(remote): add `ControlPersist=60s` to SSH control masters and handle `SIGHUP`/`SIGTERM`/`SIGINT` so closing a terminal tears down the master and removes `/tmp/croft-ssh-*` (#1006).
