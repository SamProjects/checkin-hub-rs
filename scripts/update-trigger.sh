#!/bin/sh
set -eu
umask 077
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

app=/opt/checkin-hub-rs
updater=$app/checkin-updater
lock=$app/.update-trigger.lock

protected() {
    [ ! -L "$1" ] &&
        [ "$(stat -c '%u:%g' "$1")" = 0:0 ] &&
        mode=$(stat -c %a "$1") &&
        [ "$((0$mode & 022))" -eq 0 ]
}

[ "$(id -u)" = 0 ] && [ "$#" -eq 1 ] || exit 1
uid=${1%:*}
gid=${1#*:}
for number in "$uid" "$gid"; do
    case "$number" in ''|*[!0-9]*|0*) exit 1 ;; esac
    [ "${#number}" -le 10 ] && [ "$number" -le 4294967294 ] || exit 1
done
[ "$1" = "$uid:$gid" ] || exit 1

for dir in / /opt "$app"; do
    [ -d "$dir" ] && protected "$dir" || exit 1
done
[ -f "$updater" ] && [ -x "$updater" ] && protected "$updater" || exit 1

pending() {
    [ -f "$app/bin/.work/transaction" ] || [ -d "$app/.upgrade/inbox/request" ]
}

restart_service() {
    if [ -f /etc/openwrt_release ]; then
        /etc/init.d/checkin-hub-rs restart 9>&-
    else
        /usr/bin/systemctl restart checkin-hub-rs.service 9>&-
    fi
}

pending || exit 0
if [ -e "$lock" ] || [ -L "$lock" ]; then
    [ -f "$lock" ] && protected "$lock" || exit 1
fi
exec 9>>"$lock"
flock -n 9 || exit 0
pending || exit 0

status=0
"$updater" apply "$1" 9>&- || status=$?
case "$status" in
    42)
        restart_service || :
        status=0
        "$updater" verify "$1" 9>&- || status=$?
        if [ "$status" -eq 43 ]; then
            restart_service
        else
            exit "$status"
        fi
        ;;
    43) restart_service ;;
    *) exit "$status" ;;
esac
