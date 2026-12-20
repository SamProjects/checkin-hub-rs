#!/bin/sh
set -eu
umask 077
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

app=/opt/checkin-hub-rs
upgrade=$app/.upgrade
work=$upgrade/work
helper=$app/openwrt-update.sh
key=$upgrade/release.pub
unit_dir=/etc/systemd/system
unit=checkin-hub-rs-update
service=$unit_dir/$unit.service
timer=$unit_dir/$unit.timer
systemctl=/usr/bin/systemctl

die() {
    printf '%s\n' "$*" >&2
    exit 1
}

trusted() {
    [ ! -L "$1" ] || die "不允许符号链接：$1"
    entry_owner=$(stat -c '%u:%g' "$1") || die "无法检查：$1"
    entry_mode=$(stat -c '%a' "$1") || die "无法检查：$1"
    [ "$entry_owner" = 0:0 ] && [ "$((0$entry_mode & 022))" -eq 0 ] ||
        die "路径须由 root:root 所有，且其他用户不可写：$1"
}

trusted_dir() {
    [ -d "$1" ] || die "目录不存在：$1"
    trusted "$1"
}

trusted_file() {
    [ -f "$1" ] || die "普通文件不存在：$1"
    trusted "$1"
}

absent() {
    [ ! -e "$1" ] && [ ! -L "$1" ]
}

numeric_id() {
    case "$1" in
        ''|*[!0-9]*|0*) return 1 ;;
    esac
    [ "${#1}" -le 10 ] && [ "$1" -le 4294967294 ]
}

usage() {
    die '用法：install-systemd-update.sh [UID GID | --uninstall]'
}

[ "$(id -u)" = 0 ] || die '请以 root 执行。'
action=install
case "${1-}" in
    --uninstall)
        [ "$#" -eq 1 ] || usage
        action=uninstall
        ;;
    *)
        [ "$#" -eq 0 ] || [ "$#" -eq 2 ] || usage
        uid=${1:-10001}
        gid=${2:-10001}
        numeric_id "$uid" && numeric_id "$gid" || die 'UID 和 GID 须为有效的非零数字。'
        ;;
esac

[ -d /run/systemd/system ] && [ -x "$systemctl" ] || die '此脚本须在运行 systemd 的 Linux 主机上执行。'
for tool in stat flock mktemp cmp; do
    command -v "$tool" >/dev/null 2>&1 || die "缺少命令：$tool"
done
for dir in / /opt "$app" /etc /etc/systemd "$unit_dir" /usr /usr/bin; do
    trusted_dir "$dir"
done
trusted_file "$systemctl"
for file in "$service" "$timer" "$helper"; do
    if ! absent "$file"; then
        trusted_file "$file"
    fi
done

if [ "$action" = install ]; then
    trusted_file /usr/bin/jq
    [ -x /usr/bin/jq ] || die '缺少命令：/usr/bin/jq'
    for tool in curl sha256sum tar timeout sync logger usign; do
        command -v "$tool" >/dev/null 2>&1 || die "缺少命令：$tool"
    done
    trusted_file "$app/checkin-hub-rs"
    [ -x "$app/checkin-hub-rs" ] || die "程序不可执行：$app/checkin-hub-rs"
    trusted_file "$unit_dir/checkin-hub-rs.service"
    source_dir=$(cd -P -- "$(dirname -- "$0")" && pwd -P)
    dir=$source_dir
    while [ "$dir" != / ]; do
        trusted_dir "$dir"
        dir=${dir%/*}
        dir=${dir:-/}
    done
    trusted_file "$source_dir/openwrt-update.sh"
    if absent "$upgrade"; then
        mkdir -m 0755 "$upgrade"
    fi
fi

if ! absent "$upgrade"; then
    trusted_dir "$upgrade"
    if absent "$work"; then
        mkdir -m 0700 "$work"
    fi
    trusted_dir "$work"
    [ "$(stat -c %a "$work")" = 700 ] || die "升级事务目录权限须为 0700：$work"
    if ! absent "$work/lock"; then
        trusted_file "$work/lock"
    fi
    exec 9>>"$work/lock"
    flock -n 9 || die '有升级正在执行，请稍后重试。'
    absent "$work/transaction" || die '有升级事务尚未恢复，请稍后重试。'
fi

if [ "$action" = uninstall ]; then
    if ! absent "$timer"; then
        "$systemctl" disable --now "$unit.timer" 9>&-
    fi
    if ! absent "$service"; then
        "$systemctl" stop "$unit.service" 9>&-
    fi
    rm -f "$service" "$timer" "$helper"
    "$systemctl" daemon-reload 9>&-
    printf '%s\n' '已卸载升级助手和定时任务。'
    exit 0
fi

install_tmp=
key_tmp=
inbox_tmp=
status_tmp=
service_tmp=
timer_tmp=
trap 'rm -f -- "$install_tmp" "$key_tmp" "$status_tmp" "$service_tmp" "$timer_tmp"; if [ -n "$inbox_tmp" ]; then rmdir -- "$inbox_tmp" 2>/dev/null || :; fi' EXIT
trap 'exit 1' HUP INT TERM

key_tmp=$(mktemp "$upgrade/.release-pub.XXXXXX")
"$app/checkin-hub-rs" --print-update-key > "$key_tmp" 9>&- ||
    die '无法从已安装的程序读取内置发布公钥。'
fingerprint=$(usign -F -p "$key_tmp") || die '无法验证程序内置的发布公钥。'
if absent "$key"; then
    chmod 0644 "$key_tmp"
    mv -f "$key_tmp" "$key"
else
    trusted_file "$key"
    cmp -s "$key_tmp" "$key" || die "程序内置公钥与已信任公钥不同：$key"
    chmod 0644 "$key"
fi
printf '受信任的发布公钥指纹：%s\n' "$fingerprint"

chmod 0755 "$upgrade"
if absent "$upgrade/inbox"; then
    inbox_tmp=$(mktemp -d "$upgrade/.inbox.XXXXXX")
    chmod 0700 "$inbox_tmp"
    chown "$uid:$gid" "$inbox_tmp"
    mv -f "$inbox_tmp" "$upgrade/inbox"
    inbox_tmp=
else
    [ -d "$upgrade/inbox" ] && [ ! -L "$upgrade/inbox" ] || die '升级收件箱须为普通目录。'
    [ "$(stat -c '%u:%g' "$upgrade/inbox")" = "$uid:$gid" ] ||
        die '升级收件箱已属于其他账户，请先检查并移走现有目录。'
    chmod 0700 "$upgrade/inbox"
fi

if absent "$upgrade/status"; then
    status_tmp=$(mktemp "$upgrade/.status.XXXXXX")
    printf '%s\n' idle > "$status_tmp"
    chmod 0644 "$status_tmp"
    mv -f "$status_tmp" "$upgrade/status"
else
    trusted_file "$upgrade/status"
fi
chmod 0644 "$upgrade/status"

install_tmp=$(mktemp "$app/.openwrt-update.XXXXXX")
cp "$source_dir/openwrt-update.sh" "$install_tmp"
chmod 0755 "$install_tmp"
mv -f "$install_tmp" "$helper"

service_tmp=$(mktemp "$unit_dir/.$unit.service.XXXXXX")
cat > "$service_tmp" <<'UNIT'
[Unit]
Description=Process Checkin Hub upgrade requests
Wants=network-online.target
After=network-online.target

[Service]
Type=oneshot
ExecStart=/opt/checkin-hub-rs/openwrt-update.sh
UNIT

timer_tmp=$(mktemp "$unit_dir/.$unit.timer.XXXXXX")
cat > "$timer_tmp" <<'UNIT'
[Unit]
Description=Check for queued Checkin Hub upgrade requests each minute

[Timer]
OnBootSec=1min
OnCalendar=*-*-* *:*:00
AccuracySec=1s
Persistent=true

[Install]
WantedBy=timers.target
UNIT

chmod 0644 "$service_tmp" "$timer_tmp"
mv -f "$service_tmp" "$service"
mv -f "$timer_tmp" "$timer"
"$systemctl" daemon-reload 9>&-
"$systemctl" enable --now "$unit.timer" 9>&-
printf '%s\n' '已安装升级助手和 systemd 定时任务。'
