#!/bin/sh
set -eu
umask 077
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

app=/opt/checkin-hub-rs
bin=$app/bin
program=$bin/sichen
if [ -L "$program" ] || [ ! -f "$program" ]; then program=$bin/checkin-hub-rs; fi
work=$bin/.work
backup=$work/backup
transaction=$work/transaction
lock=$app/.update-trigger.lock

absent() {
    [ ! -e "$1" ] && [ ! -L "$1" ]
}

protected() {
    [ ! -L "$1" ] &&
        [ "$(stat -c '%u:%g' "$1")" = 0:0 ] &&
        mode=$(stat -c %a "$1") &&
        [ "$((0$mode & 022))" -eq 0 ]
}

protected_program() {
    [ -f "$1" ] && protected "$1" && [ "$(stat -c %a "$1")" = 755 ]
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

[ "$(id -u)" = 0 ] && [ "$#" -eq 1 ] || exit 1
service_ids=$1
valid_ids "$service_ids" || exit 1

for dir in / /opt "$app" "$bin" "$work"; do
    [ -d "$dir" ] && protected "$dir" || exit 1
done
[ "$(stat -c %a "$bin")" = 755 ] && [ "$(stat -c %a "$work")" = 700 ] || exit 1

pending() {
    ! absent "$transaction" || [ -d "$app/.upgrade/inbox/request" ]
}

restart_service() {
    if [ -f /etc/openwrt_release ]; then
        /etc/init.d/checkin-hub-rs restart 9>&-
    else
        /usr/bin/systemctl restart checkin-hub-rs.service 9>&-
    fi
}

pending || exit 0
if ! absent "$lock"; then
    [ -f "$lock" ] && protected "$lock" || exit 1
fi
exec 9>>"$lock"
flock -n 9 || exit 0
pending || exit 0

maintenance() {
    executable=$program
    if ! absent "$transaction"; then
        [ -f "$transaction" ] && protected "$transaction" || return 1
        if ! absent "$backup"; then
            executable=$backup
        fi
    fi
    protected_program "$executable" || return 1
    "$executable" maintenance "$@" 9>&-
}

read_port() {
    port=$(maintenance port "$service_ids") || return 1
    case "$port" in ''|*[!0-9]*|0*) return 1 ;; esac
    [ "${#port}" -le 5 ] && [ "$port" -le 65535 ]
}

port=
if absent "$transaction" && ! read_port; then
    printf '%s\n' '无法读取服务的有效端口，暂不处理升级请求。' >&2
    exit 1
fi

status=0
maintenance apply "$service_ids" || status=$?
if [ "$status" -eq 42 ]; then
    status=0
    if { [ -n "$port" ] || read_port; } && restart_service; then
        maintenance verify "$service_ids" "$port" || status=$?
    else
        status=1
    fi
    if [ "$status" -ne 0 ] && [ "$status" -ne 43 ] && ! absent "$transaction"; then
        status=0
        maintenance apply "$service_ids" || status=$?
    fi
fi
case "$status" in
    43) restart_service ;;
    *) exit "$status" ;;
esac
