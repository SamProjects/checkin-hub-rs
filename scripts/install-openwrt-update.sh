#!/bin/sh
set -eu
umask 077
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

app=/opt/checkin-hub-rs
upgrade=$app/.upgrade
work=$upgrade/work
init=/etc/init.d/checkin-hub-rs
cron=/etc/crontabs/root
helper=$app/openwrt-update.sh
key=$upgrade/release.pub
marker='# checkin-hub-rs openwrt updater'
cron_line="* * * * * { [ -d $upgrade/inbox/request ] || [ -f $work/transaction ]; } && $helper $marker"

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

update_cron() {
    if [ "$action" = uninstall ] && absent "$cron"; then
        return
    fi
    cron_tmp=$(mktemp /etc/crontabs/.checkin-hub-rs.XXXXXX)
    if ! absent "$cron"; then
        trusted_file "$cron"
        awk -v suffix="$marker" 'substr($0, length($0) - length(suffix) + 1) != suffix' "$cron" > "$cron_tmp"
    fi
    if [ "$action" = install ]; then
        printf '%s\n' "$cron_line" >> "$cron_tmp"
    fi
    if [ -f "$cron" ] && cmp -s "$cron_tmp" "$cron"; then
        return
    fi
    mv -f "$cron_tmp" "$cron"
    /etc/init.d/cron restart 9>&-
}

[ "$(id -u)" = 0 ] || die '请以 root 执行。'
[ -f /etc/openwrt_release ] || die '此脚本仅适用于 OpenWrt。'
action=install
case "${1-}" in
    --uninstall)
        [ "$#" -eq 1 ] || die '用法：install-openwrt-update.sh [UID GID | --uninstall]'
        action=uninstall
        ;;
    *)
        [ "$#" -eq 0 ] || [ "$#" -eq 2 ] || die '用法：install-openwrt-update.sh [UID GID | --uninstall]'
        uid=${1:-10001}
        gid=${2:-10001}
        numeric_id "$uid" && numeric_id "$gid" || die 'UID 和 GID 须为有效的非零数字。'
        ;;
esac

for tool in stat flock mktemp awk cmp; do
    command -v "$tool" >/dev/null 2>&1 || die "缺少命令：$tool"
done
for dir in / /opt "$app" /etc /etc/init.d /etc/crontabs; do
    trusted_dir "$dir"
done
trusted_file /etc/init.d/cron
if ! absent "$cron"; then
    trusted_file "$cron"
fi

cron_tmp=
install_tmp=
key_tmp=
inbox_tmp=
status_tmp=
trap 'rm -f -- "${cron_tmp:-}" "${install_tmp:-}" "${key_tmp:-}" "${status_tmp:-}"; if [ -n "$inbox_tmp" ]; then rmdir -- "$inbox_tmp" 2>/dev/null || :; fi' EXIT
trap 'exit 1' HUP INT TERM

if [ "$action" = install ]; then
    for tool in curl jsonfilter sha256sum tar timeout sync logger usign; do
        command -v "$tool" >/dev/null 2>&1 || die "缺少命令：$tool"
    done

    trusted_file "$app/checkin-hub-rs"
    [ -x "$app/checkin-hub-rs" ] || die "程序不可执行：$app/checkin-hub-rs"
    trusted_file "$init"
    [ -x "$init" ] || die "服务脚本不可执行：$init"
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
elif absent "$upgrade"; then
    update_cron
    exit 0
fi

trusted_dir "$upgrade"
if ! absent "$helper"; then
    trusted_file "$helper"
fi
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

if [ "$action" = uninstall ]; then
    update_cron
    rm -f "$helper"
    printf '%s\n' '已卸载升级助手和定时任务。'
    exit 0
fi

source_key=$source_dir/release.pub
if absent "$key"; then
    absent "$source_key" && die "首次安装请在安装脚本旁放置受信任的 release.pub。"
    trusted_file "$source_key"
    fingerprint=$(usign -F -p "$source_key") || die "无法读取发布公钥：$source_key"
    key_tmp=$(mktemp "$upgrade/.release-pub.XXXXXX")
    cp "$source_key" "$key_tmp"
    chmod 0644 "$key_tmp"
    mv -f "$key_tmp" "$key"
else
    trusted_file "$key"
    if ! absent "$source_key"; then
        trusted_file "$source_key"
        cmp -s "$source_key" "$key" || die "安装包旁的公钥与已信任公钥不同：$key"
    fi
    fingerprint=$(usign -F -p "$key") || die "无法读取已信任的发布公钥：$key"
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

/etc/init.d/cron enable 9>&-
update_cron
printf '%s\n' '已安装升级助手和定时任务。'
