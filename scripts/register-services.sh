#!/bin/sh
set -eu
umask 077
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

register_services() (
    app=/opt/checkin-hub-rs
    program=$app/bin/checkin-hub-rs
    trigger=$app/update-trigger.sh
    name=checkin-hub-rs
    update=$name-update
    systemctl=/usr/bin/systemctl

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
    [ "$#" -ge 1 ] && [ "$#" -le 3 ] ||
        die '用法：register-services.sh SERVICE_UID:GID [监听地址]'
    service_ids=$1
    host=${2:-}
    expected_version=${3:-}
    valid_ids "$service_ids" || die 'UID 和 GID 须为非零数字。'
    case "$host" in
        ''|0.0.0.0|127.0.0.1) ;;
        *) die '为确保回环健康检查可用，监听地址须为 0.0.0.0 或 127.0.0.1。' ;;
    esac
    for dir in / /opt "$app" /etc; do
        trusted_dir "$dir"
    done

    check_program() {
        trusted_dir "$app/bin"
        for file in "$program" "$trigger"; do
            trusted_file "$file"
            [ "$(stat -c %a "$file")" = 755 ] || die "文件权限须为 0755：$file"
        done
    }

    check_ready() {
        "$program" maintenance ready "$service_ids" "$expected_version" 8>&- 9>&- ||
            die "新服务未通过回环健康检查（预期版本 $expected_version），正在恢复旧服务配置。"
    }

    trigger_lock=$app/.update-trigger.lock
    if ! absent "$trigger_lock"; then trusted_file "$trigger_lock"; fi
    if ! [ "/proc/$$/fd/8" -ef "$trigger_lock" ]; then
        exec 8>>"$trigger_lock"
    fi
    flock -n 8 || die '升级正在执行，请稍后重试。'
    managed=no
    if [ -n "$expected_version" ]; then
        managed=yes
    else
        check_program
        program_version=$("$program" --version 8>&- 9>&-)
        expected_version=${program_version#checkin-hub-rs }
    fi
    printf '%s\n' "$expected_version" | grep -Eq '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' ||
        die '主程序未报告有效的发行版本。'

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
    replacing=no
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
            if [ "$replacing" = yes ]; then
                if [ "$platform" = openwrt ]; then
                    "$primary" stop 8>&- 9>&-
                    "$primary" disable 8>&- 9>&-
                else
                    "$systemctl" disable --now "$update.timer" "$name.service" 8>&- 9>&-
                    "$systemctl" stop "$update.service" 8>&- 9>&-
                fi
            fi
            restored=yes
            if [ "$managed" = yes ] && ! rollback_installation; then
                printf '%s\n' '无法完整恢复旧安装，已保留备份。' >&2
                restored=no
                keep_backup=yes
            fi
            if [ "$platform" = openwrt ]; then
                if [ "$replacing" = yes ]; then
                    restore_file "$primary" || restored=no
                    restore_file "$cron" || restored=no
                    /etc/init.d/cron restart 8>&- 9>&-
                fi
                if [ "$old_enabled" = yes ]; then "$primary" enable 8>&- 9>&-; fi
                if [ "$restored" = yes ] && [ "$old_running" = yes ]; then "$primary" start 8>&- 9>&-; fi
            else
                if [ "$replacing" = yes ]; then
                    restore_file "$primary" || restored=no
                    restore_file "$update_service" || restored=no
                    restore_file "$update_timer" || restored=no
                    "$systemctl" daemon-reload 8>&- 9>&-
                fi
                if [ "$old_enabled" = yes ]; then "$systemctl" enable "$name.service" 8>&- 9>&-; fi
                if [ "$timer_enabled" = yes ]; then "$systemctl" enable "$update.timer" 8>&- 9>&-; fi
                if [ "$restored" = yes ]; then
                    if [ "$old_running" = yes ]; then "$systemctl" start "$name.service" 8>&- 9>&-; fi
                    if [ "$timer_running" = yes ]; then "$systemctl" start "$update.timer" 8>&- 9>&-; fi
                fi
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
    if [ -z "$host" ]; then
        host=0.0.0.0
        if [ -f "$primary" ] && awk '
            /^[[:space:]]*(ExecStart[[:space:]]*=|procd_set_param[[:space:]]+command[[:space:]])/ &&
                /(^|[[:space:]=])[\042\047]?127[.]0[.]0[.]1[\042\047]?([[:space:]]|$)/ { found = 1 }
            END { exit !found }
        ' "$primary"; then
            host=127.0.0.1
        fi
    fi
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
    procd_set_param command $program maintenance start $service_ids $host
    procd_set_param respawn
    procd_set_param stderr 1
    procd_set_param stdout 1
    procd_close_instance
}
SERVICE
        if [ -f "$cron" ]; then
            awk '!/# checkin-hub-rs (openwrt updater|update trigger)$/' "$cron" > "$backup/new-cron"
        fi
        printf '%s\n' "* * * * * $trigger $service_ids # checkin-hub-rs update trigger" >> "$backup/new-cron"
        restore=yes
        if [ -f "$primary" ]; then
            "$primary" stop 8>&- 9>&-
            "$primary" disable 8>&- 9>&-
        fi
        if [ "$managed" = yes ]; then activate_installation; fi
        check_program
        replacing=yes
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
ExecStart=$program maintenance start $service_ids $host
Restart=on-failure

[Install]
WantedBy=multi-user.target
SERVICE
        cat > "$backup/new-service" <<SERVICE
[Unit]
Description=Handle queued Checkin Hub upgrades

[Service]
Type=oneshot
ExecStart=$trigger $service_ids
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
        if [ "$managed" = yes ]; then activate_installation; fi
        check_program
        replacing=yes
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
)

case "${0##*/}" in
    register-services.sh)
        if [ "$#" -gt 2 ]; then
            printf '%s\n' '用法：register-services.sh SERVICE_UID:GID [监听地址]' >&2
            exit 1
        fi
        register_services "$@"
        ;;
esac
