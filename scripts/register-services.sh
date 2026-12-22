#!/bin/sh
set -eu
umask 077
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

app=/opt/checkin-hub-rs
updater=$app/checkin-updater
trigger=$app/update-trigger.sh
name=checkin-hub-rs
update=$name-update
systemctl=/usr/bin/systemctl
legacy_work=$app/.upgrade/work

die() {
    printf '%s\n' "$*" >&2
    exit 1
}

absent() {
    [ ! -e "$1" ] && [ ! -L "$1" ]
}

protected() {
    [ ! -L "$1" ] &&
        [ "$(stat -c '%u:%g' "$1")" = 0:0 ] &&
        mode=$(stat -c %a "$1") &&
        [ "$((0$mode & 022))" -eq 0 ]
}

trusted_dir() {
    [ -d "$1" ] && protected "$1" || die "不安全的目录：$1"
}

trusted_file() {
    [ -f "$1" ] && protected "$1" || die "不安全的文件：$1"
}

valid_ids() {
    candidate_uid=${1%:*}
    candidate_gid=${1#*:}
    [ "$1" = "$candidate_uid:$candidate_gid" ] || return 1
    for number in "$candidate_uid" "$candidate_gid"; do
        case "$number" in ''|*[!0-9]*|0*) return 1 ;; esac
        [ "${#number}" -le 10 ] && [ "$number" -le 4294967294 ] || return 1
    done
}

backup_file() {
    if ! absent "$1"; then
        trusted_file "$1"
        cp -p "$1" "$backup/${1##*/}"
    fi
}

restore_file() {
    saved=$backup/${1##*/}
    if [ -f "$saved" ]; then
        mv -f "$saved" "$1"
    else
        rm -f "$1"
    fi
}

[ "$(id -u)" = 0 ] || die '请以 root 执行。'
[ "$#" -eq 2 ] || [ "$#" -eq 3 ] ||
    die '用法：register-services.sh SERVICE_UID:GID UPDATER_UID:GID [监听地址]'
service_ids=$1
updater_ids=$2
host=${3:-0.0.0.0}
valid_ids "$service_ids" && valid_ids "$updater_ids" || die 'UID 和 GID 须为非零数字。'
case "$host" in
    0.0.0.0|127.0.0.1) ;;
    *) die '为确保回环健康检查可用，监听地址须为 0.0.0.0 或 127.0.0.1。' ;;
esac
[ "${service_ids%:*}" != "${updater_ids%:*}" ] &&
    [ "${service_ids#*:}" != "${updater_ids#*:}" ] || die '应用和升级须使用独立账户及组。'

for dir in / /opt "$app" /etc; do
    trusted_dir "$dir"
done
for file in "$updater" "$trigger"; do
    trusted_file "$file"
    [ "$(stat -c %a "$file")" = 755 ] || die "文件权限须为 0755：$file"
done

updater_version=$("$updater" --version 8>&- 9>&-) || die '无法读取升级器版本。'
expected_version=${updater_version#checkin-updater }
[ "$updater_version" = "checkin-updater $expected_version" ] &&
    printf '%s\n' "$expected_version" | grep -Eq '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' ||
    die '升级器未报告有效的发行版本。'

check_ready() {
    "$updater" ready "$service_ids" "$expected_version" 8>&- 9>&- ||
        die "新服务未通过回环健康检查（预期版本 $expected_version），正在恢复旧服务配置。"
}

# 与旧版 root 升级器及当前触发器互斥，迁移期间禁止处理升级请求。
trigger_lock=$app/.update-trigger.lock
if ! absent "$trigger_lock"; then trusted_file "$trigger_lock"; fi
if ! [ "/proc/$$/fd/8" -ef "$trigger_lock" ]; then
    exec 8>>"$trigger_lock"
fi
flock -n 8 || die '升级正在执行，请稍后重试。'
if ! absent "$legacy_work"; then
    trusted_dir "$app/.upgrade"
    trusted_dir "$legacy_work"
    if ! absent "$legacy_work/lock"; then trusted_file "$legacy_work/lock"; fi
    if ! [ "/proc/$$/fd/9" -ef "$legacy_work/lock" ]; then
        exec 9>>"$legacy_work/lock"
    fi
    flock -n 9 || die '旧版升级正在执行，请稍后重试。'
    absent "$legacy_work/transaction" || die '旧版升级事务尚未恢复。'
fi

if [ -f /etc/openwrt_release ]; then
    platform=openwrt
    trusted_dir /etc/init.d
    trusted_dir /etc/crontabs
    primary=/etc/init.d/$name
    cron=/etc/crontabs/root
    trusted_file /etc/init.d/cron
else
    platform=systemd
    trusted_dir /etc/systemd
    trusted_dir /etc/systemd/system
    [ -x "$systemctl" ] && [ -d /run/systemd/system ] || die '找不到运行中的 systemd。'
    primary=/etc/systemd/system/$name.service
    update_service=/etc/systemd/system/$update.service
    update_timer=/etc/systemd/system/$update.timer
fi

backup=$(mktemp -d "$app/.service-registration.XXXXXX")
restore=no
keep_backup=no
old_running=no
old_enabled=no
timer_running=no
timer_enabled=no

finish() {
    result=$?
    trap - EXIT HUP INT TERM
    set +e
    if [ "$restore" = yes ]; then
        if [ "$platform" = openwrt ]; then
            "$primary" stop 8>&- 9>&-
            "$primary" disable 8>&- 9>&-
            restore_file "$primary"
            restore_file "$cron"
            /etc/init.d/cron restart 8>&- 9>&-
            if [ "$old_enabled" = yes ]; then "$primary" enable 8>&- 9>&-; fi
            if [ "$old_running" = yes ]; then "$primary" start 8>&- 9>&-; fi
        else
            "$systemctl" disable --now "$update.timer" "$name.service" 8>&- 9>&-
            "$systemctl" stop "$update.service" 8>&- 9>&-
            restore_file "$primary"
            restore_file "$update_service"
            restore_file "$update_timer"
            "$systemctl" daemon-reload 8>&- 9>&-
            if [ "$old_enabled" = yes ]; then "$systemctl" enable "$name.service" 8>&- 9>&-; fi
            if [ "$timer_enabled" = yes ]; then "$systemctl" enable "$update.timer" 8>&- 9>&-; fi
            if [ "$old_running" = yes ]; then "$systemctl" start "$name.service" 8>&- 9>&-; fi
            if [ "$timer_running" = yes ]; then "$systemctl" start "$update.timer" 8>&- 9>&-; fi
        fi
    fi
    if [ "$keep_backup" = yes ]; then
        printf '旧服务定义和定时配置备份：%s\n' "$backup"
    else
        rm -rf "$backup"
    fi
    exit "$result"
}
trap finish EXIT
trap 'exit 1' HUP INT TERM

backup_file "$primary"
if [ "$platform" = openwrt ]; then
    backup_file "$cron"
    if [ -f "$primary" ]; then
        if "$primary" enabled 8>&- 9>&-; then old_enabled=yes; fi
        if "$primary" running 8>&- 9>&-; then old_running=yes; fi
    fi
    cat > "$backup/new-primary" <<SERVICE
#!/bin/sh /etc/rc.common
START=95
USE_PROCD=1

start_service() {
    procd_open_instance
    procd_set_param command $updater start $service_ids $host
    procd_set_param respawn
    procd_set_param stderr 1
    procd_set_param stdout 1
    procd_close_instance
}
SERVICE
    if [ -f "$cron" ]; then
        awk '!/# checkin-hub-rs (openwrt updater|update trigger)$/' "$cron" > "$backup/new-cron"
    fi
    printf '%s\n' "* * * * * $trigger $updater_ids $service_ids # checkin-hub-rs update trigger" >> "$backup/new-cron"
    restore=yes
    if [ -f "$primary" ]; then
        "$primary" stop 8>&- 9>&-
        "$primary" disable 8>&- 9>&-
    fi
    chmod 0755 "$backup/new-primary"
    mv -f "$backup/new-primary" "$primary"
    mv -f "$backup/new-cron" "$cron"
    "$primary" enable 8>&- 9>&-
    "$primary" start 8>&- 9>&- ||
        die 'procd 无法启动新服务，正在恢复旧服务配置。'
    check_ready
    "$primary" running 8>&- 9>&- ||
        die 'procd 未报告新服务正在运行，正在恢复旧服务配置。'
    /etc/init.d/cron restart 8>&- 9>&-
else
    backup_file "$update_service"
    backup_file "$update_timer"
    if "$systemctl" is-active --quiet "$name.service" 8>&- 9>&-; then old_running=yes; fi
    if "$systemctl" is-enabled --quiet "$name.service" 8>&- 9>&-; then old_enabled=yes; fi
    if "$systemctl" is-active --quiet "$update.timer" 8>&- 9>&-; then timer_running=yes; fi
    if "$systemctl" is-enabled --quiet "$update.timer" 8>&- 9>&-; then timer_enabled=yes; fi

    cat > "$backup/new-primary" <<SERVICE
[Unit]
Description=Checkin Hub
After=network.target

[Service]
WorkingDirectory=$app
ExecStart=$updater start $service_ids $host
Restart=on-failure

[Install]
WantedBy=multi-user.target
SERVICE
    cat > "$backup/new-service" <<SERVICE
[Unit]
Description=Handle queued Checkin Hub upgrades

[Service]
Type=oneshot
ExecStart=$trigger $updater_ids $service_ids
SERVICE
    cat > "$backup/new-timer" <<'TIMER'
[Unit]
Description=Check for queued Checkin Hub upgrades each minute

[Timer]
OnBootSec=1min
OnCalendar=*-*-* *:*:00
AccuracySec=1s
Persistent=true

[Install]
WantedBy=timers.target
TIMER
    restore=yes
    if [ -f "$update_timer" ]; then "$systemctl" stop "$update.timer" 8>&- 9>&-; fi
    if [ -f "$update_service" ]; then "$systemctl" stop "$update.service" 8>&- 9>&-; fi
    if [ -f "$primary" ]; then "$systemctl" stop "$name.service" 8>&- 9>&-; fi
    chmod 0644 "$backup/new-primary" "$backup/new-service" "$backup/new-timer"
    mv -f "$backup/new-primary" "$primary"
    mv -f "$backup/new-service" "$update_service"
    mv -f "$backup/new-timer" "$update_timer"
    "$systemctl" daemon-reload 8>&- 9>&-
    "$systemctl" enable --now "$name.service" 8>&- 9>&- ||
        die 'systemd 无法启动新服务，正在恢复旧服务配置。'
    check_ready
    "$systemctl" is-active --quiet "$name.service" 8>&- 9>&- ||
        die 'systemd 未报告新服务正在运行，正在恢复旧服务配置。'
    "$systemctl" enable --now "$update.timer" 8>&- 9>&-
fi
if [ -f "$backup/${primary##*/}" ]; then
    keep_backup=yes
fi
restore=no
