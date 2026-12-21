# checkin-hub-rs

用 Rust 写的轻量签到调度工具，打算用来替代青龙面板，主要跑在 ARMv7 OpenWrt 软路由和 Linux 服务器上。

## OpenWrt 面板升级

首次须由管理员手动安装支持面板升级的 Linux 发布包。以 root 将对应架构的官方包解压到受保护目录，例如 `/root/checkin-release`。将主程序安装到 `/opt/checkin-hub-rs/checkin-hub-rs`，并在同一目录准备原有的 `config.toml`。新部署可从 `config.example.toml` 开始。安装目录和配置须由 root 拥有，服务账户须能读取配置及写入配置指定的数据和插件目录。保留已有数据和配置的备份。

确保系统提供 `curl`、`jsonfilter`、`sha256sum`、`tar`、`flock`、`timeout` 和 `usign`。升级助手复用现有的 `/etc/init.d/checkin-hub-rs` procd 服务。该服务须运行 `/opt/checkin-hub-rs/checkin-hub-rs`，使用 `--run-as 10001:10001` 并监听可从路由器本机访问的 5700 端口。程序和服务脚本须由 root 所有，禁止其他账户写入。发布者在自己可信的设备上生成 usign 签名密钥：

```sh
usign -G -s release.sec -p release.pub
```

将 `release.sec` 的全文存入本人可信 GitHub 仓库的 Actions secret `CHECKIN_RELEASE_SIGNING_KEY`，将 `release.pub` 的全文存入 Actions secret `CHECKIN_RELEASE_PUBLIC_KEY`。未设置同名 secret 时，发布流程使用 Actions 仓库变量 `CHECKIN_RELEASE_PUBLIC_KEY`。公钥配置须保留原有的两行。Linux 标签发布会在打包时验证公钥已嵌入二进制，公钥缺失或校验失败时停止上传 Linux 包。签名作业缺少私钥或验签失败时会报错并停止上传签名。安装器通过受保护的本机程序导出内置公钥并显示指纹，首次将公钥固定到 `/opt/checkin-hub-rs/.upgrade/release.pub`。可在生成公钥的设备上运行 `usign -F -p release.pub` 对照指纹。缺少内置公钥或公钥与已固定值不一致时，安装会停止。完成首次手动部署后执行：

```sh
cd /root/checkin-release
./install-openwrt-update.sh
```

脚本按 `10001:10001` 创建升级收件箱。若现有 procd 服务使用其他 UID 和 GID，运行 `./install-openwrt-update.sh UID GID` 并填入相同的数字。

安装后可在管理面板申请升级。助手通过 root cron 处理请求，只接受同一主次版本系列的更高补丁版本，例如 `0.3.2` 到 `0.3.3`。来源固定为项目官方 GitHub Releases HTTPS 地址，先校验 GitHub 提供的 SHA-256 digest，再用已信任的公钥验证 usign 签名。升级源固定。健康检查失败时，回滚只恢复程序文件，数据库、配置和插件需使用自己的备份恢复。

以 root 执行 `./install-openwrt-update.sh --uninstall` 可移除升级助手和对应 cron 项，保留 procd 服务以及程序、配置、数据、已信任的公钥和升级状态。重新安装时继续使用原账户，或由管理员检查并移走原收件箱后指定新账户。

普通 Linux 的安装步骤见 [systemd 面板升级](docs/systemd-update.md)。

## 0.3.1 插件网络权限

每个 JavaScript 入口都要在头部用一行 `// @domains` 声明网络访问范围。无需联网的插件使用 `// @domains none`。多个域名用英文逗号分隔，每个入口最多 64 个。普通域名仅匹配自身，`*.smzdm.com` 匹配任意深度的子域。请求仅支持 HTTP 和 HTTPS，重定向到的域名也必须在声明范围内。

升级后请在面板重新同步已有订阅并审核声明的域名。自行维护的插件需要为入口补上声明。使用 `plugin add` 安装时，终端会列出所有请求访问的域名，输入 `yes` 后才会写入脚本。

## 0.3.0 数据保护与升级

**升级前务必停止所有旧进程并离线备份完整数据目录、配置和插件。** 首次启动会在数据目录创建随机的 `secrets.key` 文件，使用 AES-256-GCM 迁移数据库中的环境变量值、设置、插件缓存值、运行摘要和正文、登录用户名及 IP。迁移需要额外的磁盘空间，历史日志较多的设备请先检查容量。不要用旧程序打开已迁移的数据库。需要回滚时，请还原升级前备份。

- **保护密钥**。请将 `secrets.key` 与数据库分别安全备份。Linux 权限应为 0600，所有者须为实际运行账户。缺失或错误的密钥会阻止启动，不能通过重置管理员密码恢复。不要将密钥和数据库一起上传。Windows 请使用专用账户并限制目录 ACL。
- **保护主机**。加密范围不包含 TOML、旧 `store.json`、历史备份、任务名称、命令参数、脚本源码、订阅地址及其他元数据。不要在这些位置填写不必要的凭证。迁移不保证擦除旧介质中的历史副本。应使用私有目录、受控备份和 HTTPS 或 SSH 隧道。主机管理员及可读取密钥和数据库的进程仍有能力读取数据。
- **管理接口**。已保存的环境变量不回显，编辑时留空保留原值，改名需重填。通知接口只返回渠道状态。修改时完整重填要替换的渠道，未提交的渠道保持不变。关闭标签页会清除浏览器内该会话，主动注销撤销全部管理会话。
- **插件授权**。默认仅向插件提供声明的全局变量。建议先审核、安装插件，再在本地 `[global]` 设置 `lock_plugins = true` 禁止面板写入脚本和同步订阅。要同时限制全局变量读取权限，使用下面的入口清单。设置清单后自动锁定插件，未列出的入口无法读取全局变量。任务本身的账号、任务专属环境和插件缓存仍会提供给该任务。修改本地配置后重启服务。
- **日志**。宿主会过滤已知凭证原文及常见 Cookie 片段，无法保证识别所有拆分、变形、编码或动态生成的秘密。只安装可信插件，并定期检查日志和外发通知。

```toml
[global]
plugin_env = { "checkin-hub-rs-plugins/quark/quark_checkin" = ["QUARK_COOKIE"] }
```

入口名以 `plugin list` 实际输出为准。已有 `[global]` 时只添加其中的配置项。仅配置 `plugin_env = {}` 可禁止所有插件读取全局环境变量。

## 0.2.2 Linux 原生降权

推荐让服务管理器直接使用专用非特权账户运行。Linux 下通过 root 启动时，程序会在初始化异步运行时、读取业务配置、打开数据库和监听端口之前，切换到本地 `/etc/passwd` 中的 `checkin-hub` 账户。也可以在启动参数中指定专用 UID 和 GID。找不到账户、指定零值、降权或校验失败都会退出。不要将二进制设为 setuid。

```sh
# 在服务目录运行，示例数字须替换为本机专用账户对应的非零 UID 和 GID
./checkin-hub-rs --run-as 10001:10001 -c config.toml daemon --host 127.0.0.1 --port 5700
```

- 升级已有 root 部署前先停服并备份。将程序放在专用账户可遍历的目录中，确保它能读配置和执行程序，但不能修改程序、启动脚本或配置。由管理员提前创建数据和插件目录，赋予专用账户读写权限，包括已有数据库、WAL 和缓存文件。程序不会递归修改文件所有者。
- `--run-as` 只切换进程身份，不创建账户。请先核实数字未被其他服务占用。未指定参数时仅自动查找名为 `checkin-hub` 的账户。Linux 需要可读取的 `/proc/self/status` 来校验降权结果。
- 如使用 OpenWrt procd 或 systemd，优先直接指定低权限用户和组。不要给服务附加特权组、额外 capabilities 或敏感的继承文件描述符。启动后在 `/proc/<PID>/status` 查看 Uid、Gid、CapEff 与 NoNewPrivs。
- 本版本不会改变已运行的旧进程，替换后需要重启。容器默认已是非特权用户，不需要额外指定 `--run-as`。

## 0.2.1 安全升级

- 从旧版升级前停服并备份配置和整个数据目录。已有管理员无需初始化码，会话签名更新后请重新登录。旧版本容器用户请确认挂载目录权限，再升级镜像。
- 建议使用独立非特权用户运行。主程序、配置和外部任务代码由部署管理员管理，服务账号仅需对数据和插件目录有写权限。插件目录与外部可执行文件、解释器脚本、系统配置必须分开。请勿将 Docker 套接字或主机系统目录挂载给服务。
- 只允许执行本机 TOML 中已启用、任务名和完整参数一致的绝对路径命令。旧面板内单独创建的外部任务需要先补充本机配置。已存在数据库时请核对两个位置的名称、参数和命令。外部进程不再继承全局变量或服务进程环境，额外变量请通过该任务的 `env` 明确提供。不要在参数中存放秘密。
- JS 模块请使用入口目录内的 `./lib/client.js` 等显式相对路径，不支持目录链接。插件会访问所声明的环境变量和网络，请只使用审核过的订阅源。宿主未提供操作系统级插件隔离。
- 面板仅保留检查版本与官方发布页链接。请由部署管理员核对发布包后更新程序，或拉取标明版本的容器镜像。

## 为什么做这个

青龙面板在软路由上太重了（Node / Python / 内存占用），但纯 Rust 写死所有签到任务又不好扩展，别人想加一个站点还得会 Rust 重新编译。

所以折中了一下：
- 调度、配置、通知、KV 存储用 Rust 写，静态编译成单个二进制，不依赖系统里的 Node 或 Python。
- 签到逻辑用内置的 QuickJS 跑 `.js` 插件，丢进 `plugins/` 目录就能用，改完脚本也不用重编主程序。
- 遇到需要浏览器环境或者手头已经写好的独立程序（Go / Python / Shell），直接用 `exec` 模式拉起，复用同一套定时和通知。

## 快速开始

### 方式 1：Docker 部署（推荐）

```bash
docker run -d \
  --name checkin-hub-rs \
  --restart unless-stopped \
  --cap-drop ALL --security-opt no-new-privileges \
  -p 127.0.0.1:5700:5700 \
  -v checkin-data:/app/data \
  -v checkin-plugins:/app/plugins \
  -e TZ=Asia/Shanghai \
  ghcr.io/samprojects/checkin-hub-rs:0.3.0
```

新安装请在可信的主机终端执行 `docker exec checkin-hub-rs cat /app/data/setup-code`，将初始化码填入面板。不要分享该文件或将它写入日志。既有用户应继续使用原卷和挂载目录，切勿直接用新卷替换已有数据。

如采用 [docker-compose.yml](docker-compose.yml)，先准备 `./config.toml`、`./data` 和 `./plugins`。新安装可复制 `config.example.toml`，避免覆盖原配置。容器使用 UID/GID 10001，须能读取配置和读写这两个目录。在主机端只对该服务的专用目录授权，不要开放全局写权限。确认后执行 `docker compose up -d`。默认仅在本机发布端口，远程管理请使用 SSH 隧道或可信的 HTTPS 反向代理。

### 方式 2：二进制压缩包运行（OpenWrt / Linux / Windows）

从 Releases 下载对应平台压缩包解压后，直接运行附带的启动脚本（首次会自动将 `config.example.toml` 复制为正式的 `config.toml`，后续升级不会覆盖你的配置）：

- **Linux / OpenWrt**：`./start.sh`
- **Windows**：双击 `start.bat`

启动后浏览器访问 `http://127.0.0.1:5700`，首次打开需读取本机数据目录内的 `setup-code` 文件（默认 `data/setup-code`），再设置管理员账号与密码。初始化完成后该码失效。

### CLI 常用命令

```bash
# 生成示例配置
./checkin-hub-rs init

# 查看已安装的 JS 插件
./checkin-hub-rs plugin list

# 手动跑一次指定任务（--no-notify 调试时不发推送）
./checkin-hub-rs run hello-demo --no-notify

# 查看任务列表和下次执行时间
./checkin-hub-rs list

# 常驻运行（带 Web UI，默认端口 5700）
./checkin-hub-rs -c config.toml daemon --port 5700
```

从远程安装单个插件：

```bash
./checkin-hub-rs plugin add https://raw.githubusercontent.com/<user>/<repo>/main/plugins/foo.js
```

## 写一个 JS 插件

在 `plugins/` 下新建 `<name>.js`（多文件可以建 `<name>/index.js`，支持 ES Module `import`），导出 `run(ctx)`：

```javascript
// @name    my-site
// @title   某网站签到
// @cron    0 8 * * *
// @fields  cookie
// @domains example.com

export async function run(ctx) {
  const res = await ctx.http.get("https://example.com/api/checkin", {
    headers: { Cookie: ctx.account.cookie },
  });
  const data = res.json();
  return {
    ok: res.ok && data.code === 0,
    summary: data.msg || "签到完成",
    details: "可选的补充详情",
  };
}
```

`ctx` 里提供的接口：
- `ctx.account`：`config.toml` 里当前账号的配置字段
- `ctx.http`：`get(url, opts?)`、`post(url, body, opts?)`、`request(opts)`，底层走 `reqwest + rustls`
- `ctx.crypto`：`md5`、`sha256`、`hmacSha256`、`base64Encode`、`base64Decode`、`urlEncode`、`urlDecode`
- `ctx.store`：`get(k)`、`set(k, v)`、`delete(k)`，落盘在 `data/checkin.db`，方便存刷新后的 token/cookie
- `ctx.log`：`info` / `warn` / `error`
- `ctx.sleep(ms)`：异步延时

## 托管外部程序 (`exec`)

`config.toml` 里把 `type` 设为 `"exec"`，填好 `command` 和 `args` 即可。

运行时会注入三个环境变量：`CHECKIN_TASK_NAME`、`CHECKIN_ACCOUNT_LABEL`、`CHECKIN_ACCOUNT_JSON`。
如果外部程序在 `stdout` 最后一行输出 `{"ok": true, "summary": "...", "details": "..."}`，会自动解析并发通知；老程序不改输出也能跑，会按退出码和最后几行日志兜底。

## 通知渠道

目前内置了 Bark、企业微信、钉钉、Telegram、PushPlus、Server酱 和通用 Webhook，具体字段见 [config.example.toml](config.example.toml)。

## 编译与发布

本地编译：

```bash
cargo build --release
```

仓库里配了 GitHub Actions（`.github/workflows/release.yml`），推 `v*` tag 会自动静态编译以下目标并上传到 Releases：
- `x86_64-unknown-linux-musl`
- `aarch64-unknown-linux-musl`
- `armv7-unknown-linux-musleabihf`（OpenWrt）

## License

MIT

## 0.2.0 升级说明

- 停止旧服务后备份整个数据目录和配置文件。首次启动会把旧版 `store.json` 的键值导入 SQLite 一次，旧文件保留作备份。升级后缓存写入 `checkin.db`。回滚时恢复升级前的数据目录。
- 旧管理员首次登录后密码摘要会升级。修改密码会注销其他会话。请仅在可信网络初始化面板，并通过 HTTPS 反向代理访问。内置 HTTP 服务使用 HTTP/1.1。
- 插件应在前 35 行用 `// @fields A, B` 声明需要的全局环境变量。旧插件缺少声明时需要更新。配置文件的任务名称、类型、插件与命令须与数据库匹配才能关联私有账号、工作目录及任务环境。仅安装可信插件。
- 手动与定时任务共享 2 个执行槽位，最多保留 128 个不同任务的执行或等待状态。已有执行时跳过同任务的再次触发。每个服务最多同时处理 20 个 HTTP 连接，额外请求在系统连接队列等待。错过的时间点不逐个重放。
- QuickJS 每个运行时的堆上限为 4 MiB、栈上限为 256 KiB，HTTP 解压响应最多 1 MiB。外部命令标准输出和标准错误各限 64 KiB。请根据设备能力控制数据量和外部命令的资源使用。
- 在 `[global]` 设置 `max_log_entries = 2000` 可按小时分别保留最近 2000 条执行与登录日志。设为 0 或省略时不自动删除。
- Linux 本地压测可执行 `python3 tests/load.py target/release/checkin-hub-rs 128`。脚本在临时目录中创建账号和示例任务，验证运行成功数，并检查服务进程的 VmHWM 是否低于 10240 KiB。结果取决于构建目标与负载，不包括子进程、内核连接队列或外部站点。
