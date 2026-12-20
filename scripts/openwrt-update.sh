#!/bin/sh
# Root entry point for a requested patch upgrade on OpenWrt or systemd Linux.
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin
LC_ALL=C
export PATH LC_ALL
umask 077

root=/opt/checkin-hub-rs
program=$root/checkin-hub-rs
helper=$root/openwrt-update.sh
init=/etc/init.d/checkin-hub-rs
unit=/etc/systemd/system/checkin-hub-rs.service
systemctl=/usr/bin/systemctl
jq=/usr/bin/jq
state=$root/.upgrade
public_key=$state/release.pub
inbox=$state/inbox
request=$inbox/request
work=$state/work
upstream=https://github.com/SamProjects/checkin-hub-rs
latest=https://api.github.com/repos/SamProjects/checkin-hub-rs/releases/latest

log() {
    logger -t checkin-hub-rs-upgrade -- "$1"
}

die() {
    log "$1"
    exit 1
}

protected() {
    [ ! -L "$1" ] && [ "$(stat -c %u "$1")" = 0 ] || return 1
    mode=$(stat -c %a "$1") || return 1
    [ "$((0$mode & 022))" = 0 ]
}

protected_dir() {
    [ -d "$1" ] && protected "$1"
}

protected_executable() {
    [ -f "$1" ] && [ -x "$1" ] && protected "$1"
}

[ "$(id -u)" = 0 ] || exit 1
[ -d "$request" ] || [ -f "$work/transaction" ] || exit 0

for path in / /opt "$root" /etc "$state"; do
    protected_dir "$path" || die 'Unsafe upgrade directory'
done
for path in "$program" "$helper"; do
    protected_executable "$path" || die 'Unsafe upgrade executable'
done
if [ -e /etc/openwrt_release ]; then
    openwrt=1
    protected_dir /etc/init.d && protected_executable "$init" || die 'Unsafe OpenWrt init script'
else
    openwrt=0
    for path in /etc/systemd /etc/systemd/system /usr /usr/bin; do
        protected_dir "$path" || die 'Unsafe systemd directory'
    done
    [ -f "$unit" ] && protected "$unit" || die 'Unsafe systemd service unit'
    protected_executable "$systemctl" && protected_executable "$jq" || die 'Missing or unsafe systemd upgrade dependency'
fi
[ -d "$inbox" ] && [ ! -L "$inbox" ] &&
    [ "$(stat -c %u "$inbox")" != 0 ] &&
    [ "$(stat -c %a "$inbox")" = 700 ] || die 'Unsafe upgrade inbox'

if [ ! -d "$work" ]; then
    mkdir -m 700 "$work" 2>/dev/null || [ -d "$work" ] || die 'Cannot create upgrade work directory'
fi
protected_dir "$work" && [ "$(stat -c %a "$work")" = 700 ] || die 'Unsafe upgrade work directory'
device=$(stat -c %d "$root")
[ "$(stat -c %d "$state")" = "$device" ] &&
    [ "$(stat -c %d "$work")" = "$device" ] || die 'Upgrade work directory must share the program filesystem'
if [ -e "$work/lock" ] || [ -L "$work/lock" ]; then
    [ -f "$work/lock" ] && protected "$work/lock" || die 'Unsafe upgrade lock'
fi
command -v flock >/dev/null || die 'Missing flock command'
exec 9>"$work/lock"
flock -n 9 || exit 0

status() {
    case $1 in idle|running|success|failed|rollback) ;; *) return 1 ;; esac
    if [ -e "$state/status" ] || [ -L "$state/status" ]; then
        [ -f "$state/status" ] && protected "$state/status" || return 1
    fi
    printf '%s\n' "$1" > "$work/status" &&
        chmod 0644 "$work/status" &&
        mv -f "$work/status" "$state/status"
}

restart() {
    if [ "$openwrt" = 1 ]; then
        timeout -s KILL 30 "$init" restart 9>&- >/dev/null 2>&1
    else
        timeout -s KILL 30 "$systemctl" restart checkin-hub-rs.service 9>&- >/dev/null 2>&1
    fi
}

# Keep the original program until the rollback restart has completed so a later
# invocation can retry after a power loss or a failed restart.
rollback() {
    protected_executable "$work/backup" &&
        cp -p "$work/backup" "$work/restore" &&
        mv -f "$work/restore" "$program" &&
        sync &&
        restart
}

finish() {
    code=$?
    trap - EXIT HUP INT TERM
    if [ "$code" -ne 0 ]; then
        if [ -f "$work/backup" ]; then
            if rollback; then
                status rollback || die 'Cannot write rollback status'
                log 'Upgrade rolled back'
            else
                status failed || :
                die 'Rollback failed; next run will retry'
            fi
        else
            status failed || die 'Cannot write failure status'
            log 'Upgrade failed'
        fi
    fi
    rm -f "$work/transaction"
    sync
    rm -f "$work/backup" "$work/api" "$work/archive" "$work/program" \
        "$work/saved" "$work/restore" "$work/manifest" "$work/signature" "$work/health"
    exit "$code"
}

if [ -f "$work/transaction" ]; then
    trap finish EXIT
    exit 1
fi
[ -d "$request" ] && [ ! -L "$request" ] || exit 0
# A previous invocation may have committed and then lost power during cleanup.
rm -f "$work/backup"
sync
# Journal the attempt before consuming the empty directory. rmdir never follows
# a symlink and atomically rejects a directory containing files.
: > "$work/transaction"
sync
trap finish EXIT
trap 'exit 1' HUP INT TERM
status running
rmdir "$request" 2>/dev/null || die 'Cannot consume upgrade request'

version() {
    case $1 in *[!0-9.]*) return 1 ;; esac
    printf '%s\n' "$1" | grep -Eq '^(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})$'
}

current=$(timeout -s KILL 5 "$program" --version 9>&- 2>/dev/null)
case $current in 'checkin-hub-rs '*) current=${current#checkin-hub-rs } ;; *) die 'Invalid installed version' ;; esac
version "$current" || die 'Invalid installed version'

https() {
    curl -q --noproxy '*' --proto '=https' --proto-redir '=https' \
        --connect-timeout 8 --silent --fail "$@"
}

# Bound the output independently of curl's Content-Length handling.
(ulimit -f 2048 && https --max-time 30 --max-filesize 1048576 --output "$work/api" "$latest") || die 'Release metadata download failed'
[ "$(wc -c < "$work/api")" -le 1048576 ] || die 'Release metadata exceeds size limit'
read_json() {
    if [ "$openwrt" = 1 ]; then
        jsonfilter -i "$1" -e "@.$2"
    else
        case $2 in
            draft|prerelease) "$jq" -er ".$2 | tostring" "$1" ;;
            *) "$jq" -er ".$2" "$1" ;;
        esac
    fi
}

tag=$(read_json "$work/api" tag_name)
[ "$(read_json "$work/api" draft)" = false ] &&
    [ "$(read_json "$work/api" prerelease)" = false ] || die 'Release is not stable'
case $tag in v*) next=${tag#v} ;; *) die 'Invalid release tag' ;; esac
version "$next" || die 'Invalid release tag'
if [ "${current%.*}" != "${next%.*}" ] || [ "${next##*.}" -le "${current##*.}" ]; then
    status idle
    exit 0
fi

architecture=$(uname -m)
case "$architecture" in
    x86_64|aarch64) target=$architecture-unknown-linux-musl ;;
    armv7l) target=armv7-unknown-linux-musleabihf ;;
    *) die 'Unsupported architecture' ;;
esac
asset=checkin-hub-rs-$target.tar.gz
if [ "$openwrt" = 1 ]; then
    digest=$(jsonfilter -i "$work/api" -e "@.assets[@.name=\"$asset\"].digest")
else
    digest=$("$jq" -er --arg asset "$asset" '.assets[] | select(.name == $asset) | .digest' "$work/api")
fi
case $digest in sha256:*) digest=${digest#sha256:} ;; *) die 'Missing SHA-256 asset digest' ;; esac
case $digest in *[!0-9a-f]*) die 'Invalid SHA-256 asset digest' ;; esac
[ "${#digest}" -eq 64 ] || die 'Invalid SHA-256 asset digest'
[ -f "$public_key" ] && protected "$public_key" || die 'Missing or unsafe release public key'
command -v usign >/dev/null || die 'Missing usign command'
asset_url=$upstream/releases/download/$tag/$asset

(ulimit -f 131072 && https --location --max-redirs 3 --max-time 120 --max-filesize 67108864 \
    --output "$work/archive" "$asset_url") || die 'Asset download failed'
[ "$(wc -c < "$work/archive")" -le 67108864 ] || die 'Release asset exceeds size limit'
actual=$(sha256sum "$work/archive")
[ "${actual%% *}" = "$digest" ] || die 'Release asset digest mismatch'
(ulimit -f 8 && https --location --max-redirs 3 --max-time 30 --max-filesize 4096 \
    --output "$work/signature" "$asset_url.sig") || die 'Release signature download failed'
[ -s "$work/signature" ] && [ "$(wc -c < "$work/signature")" -le 4096 ] || die 'Invalid release signature size'
printf '%s\n' "checkin-hub-rs $tag $asset $digest" > "$work/manifest"
timeout -s KILL 5 usign -V -p "$public_key" -m "$work/manifest" -x "$work/signature" >/dev/null 2>&1 ||
    die 'Release signature verification failed'
(ulimit -f 131072 && timeout -s KILL 30 tar -xOzf "$work/archive" ./checkin-hub-rs > "$work/program") ||
    die 'Cannot extract release executable'
[ -s "$work/program" ] && [ "$(wc -c < "$work/program")" -le 67108864 ] ||
    die 'Invalid release executable size'
chmod 0755 "$work/program"

cp -p "$program" "$work/saved"
mv -f "$work/saved" "$work/backup"
sync
mv -f "$work/program" "$program"
sync
restart || die 'Service restart failed'

health() {
    (ulimit -f 16 && curl -q --noproxy '*' --proto '=http' --silent --fail \
        --connect-timeout 2 --max-time 2 --max-filesize 8192 \
        --output "$work/health" http://127.0.0.1:5700/api/auth/status) &&
        [ "$(wc -c < "$work/health")" -le 8192 ] &&
        read_json "$work/health" version
}
for attempt in 1 2 3 4 5 6 7 8 9 10; do
    if [ "$(health)" = "$next" ]; then
        status success
        exit 0
    fi
    sleep 1
done
die 'Service version health check failed'
