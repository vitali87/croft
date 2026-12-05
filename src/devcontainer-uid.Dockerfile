# syntax=docker/dockerfile:1
ARG BASE
FROM ${BASE}
USER root
ARG ACCOUNT
ARG HOST_UID
ARG HOST_GID
ARG IMAGE_USER
ARG CONTAINER_USER
RUN <<'UPDATE_UID'
#!/bin/sh
set -eu
entry=$(awk -F: -v name="$ACCOUNT" '$1 == name {print; exit}' /etc/passwd)
[ -n "$entry" ] || exit 0
IFS=: read -r name pass uid gid gecos home shell <<ENTRY
$entry
ENTRY
[ "$uid" != 0 ] || exit 0

id_in_use() {
    awk -F: -v id="$1" '$3 == id {found=1} END {exit !found}' "$2"
}

other_account_uses_primary_gid() {
    awk -F: -v name="$name" -v old="$gid" -v new="$HOST_GID" \
        '$1 != name && ($4 == old || $4 == new) {found=1} END {exit !found}' /etc/passwd
}

group_has_other_members() {
    awk -F: -v name="$name" -v gid="$gid" '$3 == gid {
        n = split($4, members, ",")
        for (i = 1; i <= n; i++) if (members[i] != "" && members[i] != name) found=1
    } END {exit !found}' /etc/group
}

if [ "$uid" != "$HOST_UID" ]; then
    # Docker keeps numeric USER and containerUser specifications literal.
    for runtime_user in "$IMAGE_USER" "$CONTAINER_USER"; do
        if [ "${runtime_user%%:*}" -eq "$uid" ] 2>/dev/null; then
            exit 0
        fi
    done
    if id_in_use "$HOST_UID" /etc/passwd; then
        exit 0
    fi
fi
# An empty host GID preserves the primary group when a Docker user pins a numeric GID.
HOST_GID=${HOST_GID:-$gid}
if [ "$gid" != "$HOST_GID" ]; then
    if [ "$gid" = 0 ] || id_in_use "$HOST_GID" /etc/group || \
        other_account_uses_primary_gid || group_has_other_members; then
        HOST_GID=$gid
    fi
fi
[ "$uid:$gid" != "$HOST_UID:$HOST_GID" ] || exit 0

tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
awk -F: -v OFS=: -v name="$name" -v u="$HOST_UID" -v g="$HOST_GID" \
    '$1 == name {$3=u; $4=g} {print}' /etc/passwd >"$tmp"
cat "$tmp" >/etc/passwd
if [ "$gid" != "$HOST_GID" ]; then
    awk -F: -v OFS=: -v old="$gid" -v g="$HOST_GID" \
        '$3 == old {$3=g} {print}' /etc/group >"$tmp"
    cat "$tmp" >/etc/group
fi
if [ -d "$home" ] && ! [ "$home" -ef / ]; then
    # Traverse the home itself, including a symlinked home, but never follow links below it.
    set -- "$home/."
    if [ -L "$home" ]; then
        set -- "$@" "$home"
    fi
    if [ "$uid" != "$HOST_UID" ]; then
        find "$@" -user "$uid" -exec chown -h "$HOST_UID" {} +
    fi
    if [ "$gid" != "$HOST_GID" ]; then
        find "$@" -group "$gid" -exec chown -h ":$HOST_GID" {} +
    fi
fi
UPDATE_UID
USER ${IMAGE_USER}
