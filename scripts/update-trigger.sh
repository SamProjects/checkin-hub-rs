#!/bin/sh
set -eu
umask 077
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

app=/opt/checkin-hub-rs
updater=$app/checkin-updater
lock=$app/.update-trigger.lock
transaction=$app/bin/.work/transaction

protected() {
    [ ! -L "$1" ] &&
        [ "$(stat -c '%u:%g' "$1")" = 0:0 ] &&
        mode=$(stat -c %a "$1") &&
        [ "$((0$mode & 022))" -eq 0 ]
}

valid_ids() {
    uid=${1%:*}
    gid=${1#*:}
    [ "$1" = "$uid:$gid" ] || return 1
    for number in "$uid" "$gid"; do
        case "$number" in ''|*[!0-9]*|0*) return 1 ;; esac
        [ "${#number}" -le 10 ] && [ "$number" -le 4294967294 ] || return 1
    done
}

[ "$(id -u)" = 0 ] && [ "$#" -eq 2 ] || exit 1
updater_ids=$1
service_ids=$2
valid_ids "$updater_ids" && valid_ids "$service_ids" || exit 1

for dir in / /opt "$app"; do
    [ -d "$dir" ] && protected "$dir" || exit 1
done
[ -f "$updater" ] && [ -x "$updater" ] && protected "$updater" || exit 1

pending() {
    [ -f "$transaction" ] || [ -d "$app/.upgrade/inbox/request" ]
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

read_port() {
    port=$("$updater" port "$service_ids" 9>&-) || return 1
    case "$port" in ''|*[!0-9]*|0*) return 1 ;; esac
    [ "${#port}" -le 5 ] && [ "$port" -le 65535 ]
}

port=
# Recovery rolls back without a health probe, including when the service
# configuration cannot be read. New requests need a valid port before apply.
if [ ! -f "$transaction" ] && ! read_port; then
    printf '%s\n' '无法读取服务的有效端口，暂不处理升级请求。' >&2
    exit 1
fi

status=0
"$updater" apply "$updater_ids" 9>&- || status=$?
case "$status" in
    42)
        if [ -z "$port" ] && ! read_port; then
            printf '%s\n' '无法读取服务的有效端口，正在回滚升级。' >&2
            status=0
            "$updater" apply "$updater_ids" 9>&- || status=$?
        else
            restart_service || :
            status=0
            "$updater" verify "$updater_ids" "$port" 9>&- || status=$?
        fi
        if [ "$status" -eq 43 ]; then
            restart_service
        else
            exit "$status"
        fi
        ;;
    43) restart_service ;;
    *) exit "$status" ;;
esac
