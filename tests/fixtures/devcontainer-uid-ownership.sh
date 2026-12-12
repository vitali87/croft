#!/bin/sh
# The Rust test supplies update.sh and runs this fixture in an empty directory.
set -eu
mkdir -p actual/workspace external bin
chmod 700 actual
ln -s actual home
ln -s ../external actual/link
touch external/private

# Use real find predicates with the fixture's ownership. Root can set nonzero
# IDs directly; an ordinary test user already owns the files.
if [ "$(id -u)" = 0 ]; then
    chown -Rh 1000:1000 actual home external
fi
owner=$(stat -c %u actual)
group=$(stat -c %g actual)
export HOST_UID=$((owner + 2)) HOST_GID=$((group + 2)) ACCOUNT=dev IMAGE_USER=root CONTAINER_USER=
# BusyBox find can execute its own chown applet even if PATH contains a stub.
sed 's/ chown / record-chown /g' update.sh > fixture-update.sh
cat > bin/record-chown <<'CHOWN'
#!/bin/sh
set -eu
[ "$1" = -h ]
ids=$2
shift 2
for path do printf '%s %s\n' "$ids" "$path" >> "$LOG"; done
CHOWN
chmod +x bin/record-chown
export PATH="$PWD/bin:$PATH" LOG="$PWD/changes"

for uid in "$owner" "$((owner + 1))"; do
    for gid in "$group" "$((group + 1))"; do
        echo "dev:x:$uid:$gid::$PWD/home:/bin/sh" > passwd
        echo "dev:x:$gid:" > group
        : > "$LOG"
        sh fixture-update.sh
        # Include the home link, target directory, and its contents. A nested
        # link gets its own ownership updated; its external target stays private.
        for path in "$PWD/home" "$PWD/home/." "$PWD/home/./workspace" "$PWD/home/./link"; do
            if [ "$uid" = "$owner" ]; then printf '%s %s\n' "$HOST_UID" "$path"; fi
            if [ "$gid" = "$group" ] && [ "$gid" != 0 ]; then printf ':%s %s\n' "$HOST_GID" "$path"; fi
        done | sort > expected
        sort "$LOG" > observed
        diff -u expected observed
    done
done

# A home that ultimately points to / must never trigger an ownership walk.
ln -s / root-home
echo "dev:x:$owner:$group::$PWD/root-home:/bin/sh" > passwd
echo "dev:x:$group:" > group
(find() { return 1; }; . ./fixture-update.sh)
