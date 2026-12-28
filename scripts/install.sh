#!/bin/sh
set -eu
umask 077
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

app=/opt/checkin-hub-rs
source_dir=$(cd -P -- "$(dirname -- "$0")" && pwd -P)
service_ids=
host=
manual=0

die() {
    printf '%s\n' "$*" >&2
    exit 1
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --manual) manual=1; shift ;;
        --service-ids|--host)
            [ "$#" -ge 2 ] || die "缺少 $1 的参数。"
            case "$1" in
                --service-ids) service_ids=$2 ;;
                --host) host=$2 ;;
            esac
            shift 2 ;;
        *) die "用法：install.sh [--manual] [--service-ids UID:GID] [--host HOST]" ;;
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
    [ -z "$service_ids" ] || die '手动模式使用当前用户。'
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
    owner=$(stat -c '%u:%g' "$1")
    mode=$(stat -c %a "$1")
    [ "$owner" = 0:0 ] && [ "$((0$mode & 022))" -eq 0 ] ||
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
        if free_ids "$number:$number"; then
            printf '%s:%s\n' "$number" "$number"
            return
        fi
        number=$((number + 1))
    done
    die '无法分配独立的服务账户，请指定 UID:GID。'
}

for tool in stat mktemp flock; do
    command -v "$tool" >/dev/null 2>&1 || die "缺少命令：$tool"
done
trusted_dir /
dir=$source_dir
while [ "$dir" != / ]; do
    trusted_dir "$dir"
    dir=${dir%/*}
    dir=${dir:-/}
done
for file in checkin-hub-rs register-services.sh update-trigger.sh config.example.toml; do
    trusted_file "$source_dir/$file"
done
for file in checkin-hub-rs register-services.sh; do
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
old_bin_ids=
legacy=no
if ! absent "$app/bin"; then
    [ -d "$app/bin" ] && [ ! -L "$app/bin" ] || die '旧 bin 须为普通目录。'
    old_bin_ids=$(stat -c '%u:%g' "$app/bin")
    valid_ids "$old_bin_ids" && [ "$(stat -c %a "$app/bin")" = 755 ] ||
        die '现有 bin 不属于受支持的双程序布局，已安装的单程序请使用面板升级。'
    for file in checkin-updater update-trigger.sh; do
        trusted_file "$app/$file"
    done
    legacy=yes
else
    for file in checkin-updater update-trigger.sh; do
        absent "$app/$file" || die "目标已存在：$app/$file"
    done
fi
for file in checkin-hub-rs openwrt-update.sh; do
    if ! absent "$app/$file"; then
        trusted_file "$app/$file"
        legacy=yes
    fi
done

upgrade=$app/.upgrade
if ! absent "$upgrade"; then
    trusted_dir "$upgrade"
    [ "$(stat -c '%u:%g:%a' "$upgrade")" = 0:0:755 ] || die '升级目录须为 root:root 0755。'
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
if [ -z "$existing_ids" ] && [ "$legacy" = yes ] && ! absent "$upgrade/inbox"; then
    [ -d "$upgrade/inbox" ] && [ ! -L "$upgrade/inbox" ] || die '升级收件箱须为普通目录。'
    inbox_uid=$(stat -c %u "$upgrade/inbox")
    if [ "$(stat -c %a "$upgrade/inbox")" = 700 ]; then
        existing_ids=$(stat -c '%u:%g' "$upgrade/inbox")
    elif ! absent "$app/config.toml" && [ -f "$app/config.toml" ] && [ ! -L "$app/config.toml" ]; then
        existing_ids=$inbox_uid:$(stat -c %g "$app/config.toml")
    fi
    valid_ids "$existing_ids" || die '无法识别现有服务账户。'
fi
if [ -n "$existing_ids" ]; then
    [ -z "$service_ids" ] || [ "$service_ids" = "$existing_ids" ] ||
        die '显式账户必须与现有数据目录的账户一致。'
    service_ids=$existing_ids
elif [ -n "$service_ids" ]; then
    valid_ids "$service_ids" && free_ids "$service_ids" || die '服务账户无效或已占用。'
else
    service_ids=$(choose_ids 10001)
fi

config=$app/config.toml
if ! absent "$config"; then
    [ -f "$config" ] && [ ! -L "$config" ] || die '配置须为普通文件。'
    config_mode=$(stat -c %a "$config")
    [ "$(stat -c %u "$config")" = 0 ] && [ "$((0$config_mode & 022))" -eq 0 ] ||
        die '配置须由 root 所有，且其他用户不可写。'
fi
if ! absent "$upgrade"; then
    if ! absent "$upgrade/inbox"; then
        [ -d "$upgrade/inbox" ] && [ ! -L "$upgrade/inbox" ] || die '升级收件箱须为普通目录。'
        inbox_ids=$(stat -c '%u:%g:%a' "$upgrade/inbox")
        case "$inbox_ids" in
            "$service_ids:700") ;;
            "${service_ids%:*}:${old_bin_ids#*:}:770")
                [ -n "$old_bin_ids" ] || die '旧升级收件箱的账户或权限不符。'
                ;;
            *) die '旧升级收件箱的账户或权限不符。' ;;
        esac
        absent "$upgrade/inbox/request" || die '仍有旧升级请求，请等待处理后重试。'
    fi
    if ! absent "$upgrade/work"; then
        trusted_dir "$upgrade/work"
        if ! absent "$upgrade/work/lock"; then
            trusted_file "$upgrade/work/lock"
        fi
        exec 9>>"$upgrade/work/lock"
        flock -n 9 || die '旧升级正在执行，请稍后重试。'
        absent "$upgrade/work/transaction" || die '仍有旧升级事务，请等待恢复后重试。'
    fi
fi

stage=$(mktemp -d "$app/.install.XXXXXX")
chown 0:0 "$stage"
mkdir -m 0700 "$stage/old" "$stage/new"
cleanup() {
    code=$?
    trap - EXIT HUP INT TERM
    if [ -e "$stage/retain" ]; then
        printf '旧安装备份保留在 %s/old。\n' "$stage" >&2
    else
        rm -rf "$stage"
    fi
    exit "$code"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

"$source_dir/checkin-hub-rs" --print-update-key 8>&- 9>&- > "$stage/new/release.pub"
[ -s "$stage/new/release.pub" ] || die '发布公钥为空。'
if ! absent "$upgrade/release.pub"; then
    trusted_file "$upgrade/release.pub"
    cmp -s "$stage/new/release.pub" "$upgrade/release.pub" || die '内置公钥与已固定的公钥不一致。'
    rm -f "$stage/new/release.pub"
else
    chmod 0644 "$stage/new/release.pub"
fi
version=$("$source_dir/checkin-hub-rs" --version 8>&- 9>&-)
case "$version" in
    'checkin-hub-rs '*) version=${version#checkin-hub-rs } ;;
    *) die '无法读取发布版本。' ;;
esac
printf '%s\n' "$version" | grep -Eq '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' ||
    die '无法读取发布版本。'

if absent "$config"; then
    if [ "$legacy" = yes ]; then
        sed '/^port[[:space:]]*=/d' "$source_dir/config.example.toml" > "$stage/new/config.toml"
    else
        cp "$source_dir/config.example.toml" "$stage/new/config.toml"
    fi
else
    cp "$config" "$stage/new/config.toml"
fi
chown "0:${service_ids#*:}" "$stage/new/config.toml"
chmod 0640 "$stage/new/config.toml"

mkdir -m 0755 "$stage/new/bin"
mkdir -m 0700 "$stage/new/bin/.work" "$stage/new/inbox"
chown 0:0 "$stage/new/bin" "$stage/new/bin/.work"
cp "$source_dir/checkin-hub-rs" "$stage/new/bin/"
ln -s checkin-hub-rs "$stage/new/bin/sichen"
cp "$source_dir/update-trigger.sh" "$stage/new/"
printf '%s\n' "$version" > "$stage/new/bin/version"
printf '%s\n' idle > "$stage/new/bin/status"
chown "$service_ids" "$stage/new/inbox"
chown 0:0 "$stage/new/bin/checkin-hub-rs" "$stage/new/bin/version" "$stage/new/bin/status" "$stage/new/update-trigger.sh"
chmod 0755 "$stage/new/bin/checkin-hub-rs" "$stage/new/update-trigger.sh"
chmod 0644 "$stage/new/bin/version" "$stage/new/bin/status"

exchange_entry() {
    entry=${1##*/}
    if ! absent "$1"; then
        mv "$1" "$stage/old/$entry"
    fi
    mv "$stage/new/$entry" "$1"
}

restore_entry() {
    entry=${1##*/}
    if ! absent "$stage/old/$entry" || absent "$stage/new/$entry"; then
        if ! absent "$1"; then
            mv "$1" "$stage/new/$entry" || return 1
        fi
        if ! absent "$stage/old/$entry"; then
            mv "$stage/old/$entry" "$1" || return 1
        fi
    fi
}

activate_installation() (
    absent "$upgrade/inbox/request" || die '仍有旧升级请求，请等待处理后重试。'
    if [ -n "$old_bin_ids" ]; then
        # Inspect the old transaction only. It belongs to the former updater.
        [ ! -L "$app/bin/.work" ] && absent "$app/bin/.work/transaction" ||
            die '仍有旧升级事务，请等待恢复后重试。'
    fi
    if ! absent "$config" || ! absent "$app/data/checkin.db"; then
        (cd "$app" && "$source_dir/checkin-hub-rs" --run-as "$service_ids" -c "$config" backup-before-install 8>&- 9>&-) ||
            die '升级前数据备份失败，安装已停止。'
    fi
    touch "$stage/retain"
    for name in data plugins; do
        dir=$app/$name
        if absent "$dir"; then
            mkdir -m 0700 "$stage/new/$name"
            chown "$service_ids" "$stage/new/$name"
            touch "$stage/created-$name"
            mv "$stage/new/$name" "$dir"
        else
            chmod 0700 "$dir"
        fi
    done
    if absent "$upgrade"; then
        touch "$stage/created-upgrade"
        mkdir -m 0755 "$upgrade"
    fi
    if [ -f "$stage/new/release.pub" ]; then
        touch "$stage/created-key"
        mv "$stage/new/release.pub" "$upgrade/release.pub"
    fi
    for file in checkin-hub-rs checkin-updater openwrt-update.sh; do
        if ! absent "$app/$file"; then
            mv "$app/$file" "$stage/old/$file"
        fi
    done
    exchange_entry "$config"
    exchange_entry "$upgrade/inbox"
    # Rename the whole old bin entry under the protected parent.
    exchange_entry "$app/bin"
    exchange_entry "$app/update-trigger.sh"
)

rollback_installation() (
    [ -e "$stage/retain" ] || return 0
    failed=0
    for path in "$app/update-trigger.sh" "$app/bin" "$upgrade/inbox" "$config"; do
        restore_entry "$path" || failed=1
    done
    for file in checkin-hub-rs checkin-updater openwrt-update.sh; do
        if ! absent "$stage/old/$file"; then
            mv "$stage/old/$file" "$app/$file" || failed=1
        fi
    done
    if [ -f "$stage/created-key" ]; then rm -f "$upgrade/release.pub" || failed=1; fi
    if [ -f "$stage/created-upgrade" ] && [ -d "$upgrade" ]; then rmdir "$upgrade" || failed=1; fi
    if [ -n "$data_mode" ]; then chmod "$data_mode" "$app/data" || failed=1; fi
    if [ -n "$plugins_mode" ]; then chmod "$plugins_mode" "$app/plugins" || failed=1; fi
    for name in data plugins; do
        if [ -f "$stage/created-$name" ] && [ -d "$app/$name" ]; then
            # The failed service may already have written data.
            rmdir "$app/$name" 2>/dev/null || :
        fi
    done
    [ "$failed" = 0 ] || return 1
    rm -f "$stage/retain"
)

. "$source_dir/register-services.sh"
register_services "$service_ids" "$host" "$version"
if [ "$legacy" = no ]; then
    rm -f "$stage/retain"
fi
printf '已安装 %s，服务账户 %s。\n' "$version" "$service_ids"
