#!/bin/sh
set -eu
umask 077
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

app=/opt/checkin-hub-rs
source_dir=$(cd -P -- "$(dirname -- "$0")" && pwd -P)
service_ids=
update_ids=
host=0.0.0.0
manual=0

die() {
    printf '%s\n' "$*" >&2
    exit 1
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --manual) manual=1; shift ;;
        --service-ids|--update-ids|--host)
            [ "$#" -ge 2 ] || die "缺少 $1 的参数。"
            case "$1" in
                --service-ids) service_ids=$2 ;;
                --update-ids) update_ids=$2 ;;
                --host) host=$2 ;;
            esac
            shift 2 ;;
        *) die "用法：install.sh [--manual] [--service-ids UID:GID] [--update-ids UID:GID] [--host HOST]" ;;
    esac
done

absent() {
    [ ! -e "$1" ] && [ ! -L "$1" ]
}

if [ "$(id -u)" != 0 ]; then
    manual=1
fi
if [ "$manual" = 1 ]; then
    [ "$(id -u)" != 0 ] || die '请切换到普通用户后运行手动模式。'
    [ -z "$service_ids$update_ids" ] || die '手动模式使用当前用户。'
    [ -f "$source_dir/checkin-hub-rs" ] && [ ! -L "$source_dir/checkin-hub-rs" ] ||
        die '请从发布包目录运行脚本。'
    cd "$source_dir"
    if absent config.toml; then
        cp config.example.toml config.toml
    fi
    [ -f config.toml ] && [ ! -L config.toml ] || die '配置必须是普通文件。'
    printf '%s\n' '手动模式。请在当前发布包目录运行 ./checkin-hub-rs -c config.toml daemon --host 127.0.0.1。端口由 config.toml 的 [global] port 设置。'
    exit 0
fi

trusted() {
    [ ! -L "$1" ] || die "不允许符号链接：$1"
    owner=$(stat -c %u "$1")
    mode=$(stat -c %a "$1")
    [ "$owner" = 0 ] && [ "$((0$mode & 022))" -eq 0 ] ||
        die "路径须由 root 所有，且其他用户不可写：$1"
}

trusted_dir() {
    [ -d "$1" ] || die "目录不存在：$1"
    trusted "$1"
}

trusted_file() {
    [ -f "$1" ] || die "普通文件不存在：$1"
    trusted "$1"
}

valid_id() {
    case "$1" in
        ''|*[!0-9]*|0*) return 1 ;;
    esac
    [ "${#1}" -le 10 ] && [ "$1" -le 4294967294 ]
}

valid_ids() {
    valid_id "${1%:*}" && valid_id "${1#*:}" && [ "${1%:*}:${1#*:}" = "$1" ]
}

# IDs need not have account records. Avoid IDs assigned to unrelated accounts or groups.
free_ids() {
    for entry in "passwd:${1%:*}" "group:${1#*:}"; do
        db=${entry%:*}
        number=${entry#*:}
        if command -v getent >/dev/null 2>&1; then
            line=$(getent "$db" "$number" || :)
        else
            line=$(awk -F: -v id="$number" '$3 == id {print}' "/etc/$db")
        fi
        [ -z "$line" ] || return 1
    done
    # A daemon can use numeric IDs even when no account record exists.
    ! awk -v uid="${1%:*}" -v gid="${1#*:}" '
        $1 == "Uid:" || $1 == "Gid:" {
            id = ($1 == "Uid:" ? uid : gid)
            for (i = 2; i <= NF; i++) {
                if ($i == id) { print; exit }
            }
        }
    ' /proc/[0-9]*/status 2>/dev/null | grep -q .
}

choose_ids() {
    number=$1
    while [ "$number" -lt 10100 ]; do
        if [ "$number" != "${2%:*}" ] && [ "$number" != "${2#*:}" ] &&
            free_ids "$number:$number"; then
            printf '%s:%s\n' "$number" "$number"
            return
        fi
        number=$((number + 1))
    done
    die '无法分配独立的服务账户，请指定 UID:GID。'
}

for tool in stat usign mktemp flock; do
    command -v "$tool" >/dev/null 2>&1 || die "缺少命令：$tool"
done
trusted_dir /
dir=$source_dir
while [ "$dir" != / ]; do
    trusted_dir "$dir"
    dir=${dir%/*}
    dir=${dir:-/}
done
for file in checkin-hub-rs checkin-updater register-services.sh update-trigger.sh config.example.toml; do
    trusted_file "$source_dir/$file"
done
for file in checkin-hub-rs checkin-updater register-services.sh; do
    [ -x "$source_dir/$file" ] || die "文件不可执行：$file"
done

if absent /opt; then
    mkdir -m 0755 /opt
fi
trusted_dir /opt
if absent "$app"; then
    mkdir -m 0755 "$app"
fi
trusted_dir "$app"
[ "$(stat -c '%u:%g:%a' "$app")" = 0:0:755 ] || die "$app 须为 root:root 0755。"
if ! absent "$app/.update-trigger.lock"; then
    trusted_file "$app/.update-trigger.lock"
fi
exec 8>>"$app/.update-trigger.lock"
flock -n 8 || die '安装或升级正在执行，请稍后重试。'
for file in bin checkin-updater update-trigger.sh; do
    absent "$app/$file" || die "目标已存在：$app/$file"
done
if ! absent "$app/checkin-hub-rs"; then
    trusted_file "$app/checkin-hub-rs"
fi

existing_ids=
data_mode=
plugins_mode=
for name in data plugins; do
    dir=$app/$name
    if ! absent "$dir"; then
        [ -d "$dir" ] && [ ! -L "$dir" ] || die "须为普通目录：$dir"
        ids=$(stat -c '%u:%g' "$dir")
        valid_ids "$ids" || die "目录须由专用服务账户所有：$dir"
        mode=$(stat -c %a "$dir")
        [ "$((0$mode & 07022))" -eq 0 ] || die "目录权限不安全：$dir"
        case "$name" in
            data) data_mode=$mode ;;
            plugins) plugins_mode=$mode ;;
        esac
        [ -z "$existing_ids" ] || [ "$existing_ids" = "$ids" ] ||
            die '现有数据与插件目录的账户不同。'
        existing_ids=$ids
    fi
done
if [ -n "$existing_ids" ]; then
    [ -z "$service_ids" ] || [ "$service_ids" = "$existing_ids" ] ||
        die '显式账户必须与现有数据目录的账户一致。'
    service_ids=$existing_ids
elif [ -n "$service_ids" ]; then
    valid_ids "$service_ids" && free_ids "$service_ids" || die '服务账户无效或已占用。'
else
    service_ids=$(choose_ids 10001 "$update_ids")
fi
if [ -n "$update_ids" ]; then
    valid_ids "$update_ids" && free_ids "$update_ids" || die '升级账户无效或已占用。'
else
    update_ids=$(choose_ids 10002 "$service_ids")
fi
[ "${service_ids%:*}" != "${update_ids%:*}" ] && [ "${service_ids#*:}" != "${update_ids#*:}" ] ||
    die '服务和升级账户必须使用不同的 UID 和 GID。'

upgrade=$app/.upgrade
config=$app/config.toml
fresh=0
old_inbox=
inbox_changed=0
if absent "$config"; then
    fresh=1
else
    trusted_file "$config"
fi
if ! absent "$upgrade"; then
    trusted_dir "$upgrade"
    [ "$(stat -c '%u:%g:%a' "$upgrade")" = 0:0:755 ] || die "升级目录须为 root:root 0755。"
    if ! absent "$upgrade/inbox"; then
        [ -d "$upgrade/inbox" ] && [ ! -L "$upgrade/inbox" ] || die '升级收件箱须为普通目录。'
        old_inbox=$(stat -c '%u:%g:%a' "$upgrade/inbox")
        [ "$old_inbox" = "$service_ids:700" ] || die '旧升级收件箱的账户或权限不符。'
        absent "$upgrade/inbox/request" || die '仍有旧升级请求，请等待处理后重试。'
    fi
    if ! absent "$upgrade/work"; then
        trusted_dir "$upgrade/work"
        absent "$upgrade/work/transaction" || die '仍有旧升级事务，请等待恢复后重试。'
    fi
fi

stage=$(mktemp -d "$app/.install.XXXXXX")
success=0
created_config=0
created_upgrade=0
created_inbox=0
created_pub=0
created_data=0
created_plugins=0
cleanup() {
    code=$?
    trap - EXIT HUP INT TERM
    if [ "$success" = 0 ]; then
        rm -f "$app/checkin-updater" "$app/update-trigger.sh" "$app/bin/checkin-hub-rs" "$app/bin/version" "$app/bin/status"
        rmdir "$app/bin" 2>/dev/null || :
        if [ -f "$stage/config.old" ]; then
            mv -f "$stage/config.old" "$config"
        elif [ "$created_config" = 1 ]; then
            rm -f "$config"
        fi
        if [ "$inbox_changed" = 1 ]; then
            chown "$service_ids" "$upgrade/inbox"
            chmod 0700 "$upgrade/inbox"
        elif [ "$created_inbox" = 1 ]; then
            rmdir "$upgrade/inbox" 2>/dev/null || :
        fi
        [ "$created_pub" = 0 ] || rm -f "$upgrade/release.pub"
        [ "$created_upgrade" = 0 ] || rmdir "$upgrade" 2>/dev/null || :
        [ "$created_data" = 0 ] || rmdir "$app/data" 2>/dev/null || :
        [ "$created_plugins" = 0 ] || rmdir "$app/plugins" 2>/dev/null || :
        [ -z "$data_mode" ] || chmod "$data_mode" "$app/data"
        [ -z "$plugins_mode" ] || chmod "$plugins_mode" "$app/plugins"
    fi
    rm -rf "$stage"
    exit "$code"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

"$source_dir/checkin-hub-rs" --print-update-key > "$stage/main.pub"
"$source_dir/checkin-updater" --print-update-key > "$stage/updater.pub"
usign -F -p "$stage/main.pub"
usign -F -p "$stage/updater.pub" >/dev/null
cmp -s "$stage/main.pub" "$stage/updater.pub" || die '主程序与升级器的内置公钥不一致。'
if ! absent "$upgrade/release.pub"; then
    trusted_file "$upgrade/release.pub"
    cmp -s "$stage/main.pub" "$upgrade/release.pub" || die '内置公钥与已固定的公钥不一致。'
fi
version=$("$source_dir/checkin-hub-rs" --version)
version=${version#checkin-hub-rs }
printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || die '无法读取发布版本。'

# Block the legacy worker until registration has replaced the old schedule.
if [ -d "$upgrade/work" ]; then
    if ! absent "$upgrade/work/lock"; then
        trusted_file "$upgrade/work/lock"
    fi
    exec 9>>"$upgrade/work/lock"
    flock -n 9 || die '旧升级正在执行，请稍后重试。'
    absent "$upgrade/work/transaction" || die '仍有旧升级事务，请稍后重试。'
fi

[ -z "$data_mode" ] || chmod 0700 "$app/data"
[ -z "$plugins_mode" ] || chmod 0700 "$app/plugins"
if [ "$fresh" = 1 ]; then
    cp "$source_dir/config.example.toml" "$stage/config.new"
    for name in data plugins; do
        if absent "$app/$name"; then
            mkdir -m 0700 "$app/$name"
            case "$name" in
                data) created_data=1 ;;
                plugins) created_plugins=1 ;;
            esac
            chown "$service_ids" "$app/$name"
        fi
    done
else
    cp -p "$config" "$stage/config.old"
    cp "$config" "$stage/config.new"
fi
chown "0:${service_ids#*:}" "$stage/config.new"
chmod 0640 "$stage/config.new"
[ "$fresh" = 0 ] || created_config=1
mv -f "$stage/config.new" "$config"

if absent "$upgrade"; then
    mkdir -m 0755 "$upgrade"
    created_upgrade=1
fi
if absent "$upgrade/release.pub"; then
    chown 0:0 "$stage/main.pub"
    chmod 0644 "$stage/main.pub"
    created_pub=1
    mv "$stage/main.pub" "$upgrade/release.pub"
fi
if [ -n "$old_inbox" ]; then
    absent "$upgrade/inbox/request" || die '仍有旧升级请求，请等待处理后重试。'
    inbox_changed=1
    chown "${service_ids%:*}:${update_ids#*:}" "$upgrade/inbox"
    chmod 0770 "$upgrade/inbox"
else
    mkdir -m 0770 "$stage/inbox"
    chown "${service_ids%:*}:${update_ids#*:}" "$stage/inbox"
    mv "$stage/inbox" "$upgrade/inbox"
    created_inbox=1
fi

mkdir -m 0755 "$stage/bin"
cp "$source_dir/checkin-hub-rs" "$stage/bin/"
printf '%s\n' "$version" > "$stage/bin/version"
printf '%s\n' idle > "$stage/bin/status"
chmod 0755 "$stage/bin/checkin-hub-rs"
chmod 0644 "$stage/bin/version" "$stage/bin/status"
chown "$update_ids" "$stage/bin" "$stage/bin/checkin-hub-rs" "$stage/bin/version" "$stage/bin/status"
mv "$stage/bin" "$app/bin"

for file in checkin-updater update-trigger.sh; do
    cp "$source_dir/$file" "$stage/$file"
    chown 0:0 "$stage/$file"
    chmod 0755 "$stage/$file"
    mv "$stage/$file" "$app/$file"
done
"$source_dir/register-services.sh" "$service_ids" "$update_ids" "$host"
success=1
printf '已安装 %s，服务账户 %s，升级账户 %s。\n' "$version" "$service_ids" "$update_ids"
