# 司辰面板 · SiChen Panel

[MIT-No-Claude 2.0 草案](LICENSE) · 未经事先书面授权，禁止将本项目用于 Claude。

司辰面板是用 Rust 编写的轻量自托管自动化面板，支持定时运行脚本、签到、备份和通知，适用于 OpenWrt 路由器、NAS 和 Linux 服务器。

原项目名为 checkin-hub-rs。已有部署请保留原服务名、安装目录、启动命令和插件订阅地址。新发布包为 `sichen-<架构>.tar.gz` 或 `sichen-<架构>.zip`，可执行文件为 `sichen` 或 `sichen.exe`。v0.3.21 额外提供旧名 Linux 包供旧版在线升级。旧版用户请先升级到 v0.3.21，确认升级成功后重启面板服务一次，让监督进程加载新版下载逻辑，再升级后续版本。

## 定时备份

在定时任务中选择「系统备份」，按需选择模块和多个本地或云端目标。详见[存储设置、加密与恢复](docs/cloud-backup.md)。

## Linux 安装与面板升级

OpenWrt 和使用 systemd 的 Linux 可从官方发布页下载对应架构的包。首次安装或迁移前，请停止旧服务并备份配置、完整数据目录（含 `secrets.key`）和插件。在 root 的私有目录中解压安装包，例如 /root/checkin-release，新安装先编辑解压目录中的 `config.example.toml`，再以 root 在解压目录执行：

```sh
./install.sh
```

安装器将程序放在 `/opt/checkin-hub-rs/bin/sichen` 并注册本机服务。面板以非 root 服务 UID/GID 运行，可写配置指定的数据和插件目录。同一程序的监督进程每两秒检查本地升级请求，不依赖 cron 或 systemd 定时器，空闲时不联网。发现待处理请求时，下载阶段以服务身份运行，验签和替换程序由具备本机管理员权限的更新流程完成。

新安装默认监听 `0.0.0.0:5701`，避开青龙常用的 5700 端口。需要仅本机访问时使用 `./install.sh --host 127.0.0.1`。没有 root 权限或只需手动运行时，使用 `./install.sh --manual` 初始化配置，再以普通用户执行：

```sh
./sichen -c config.toml daemon --host 127.0.0.1
```

普通用户直接启动官方 Linux 包时，程序和所在目录须归当前用户所有，不允许组或其他用户写入。目录须可写且支持硬链接，升级状态放在同目录的 `.sichen-update/`。监听 `127.0.0.1` 或 `0.0.0.0` 时支持回环健康检查。此模式没有权限隔离，建议使用独立低权限账户。只读目录仍可运行，请由部署者手动更新。

从 v0.3.18 托管安装在线升级到 v0.3.19 仍由旧触发器执行一次。新版启动后自动接手，无需修改原服务。旧定时项不会自动删除，新旧流程共用互斥锁。直接启动的旧版需先手动换成新版。

从旧双程序布局切换到新版单程序布局时，管理员须在备份后从新版发布包解压目录执行一次 `./install.sh`，以更新服务注册。安装器保留已有配置和数据。已有数据与插件目录应归同一非 root UID/GID 所有，权限为 0700。需要指定服务账户 ID 时可加 `--service-ids UID:GID`。systemd 的详细步骤见 [systemd 面板升级](docs/systemd-update.md)。

已有 `config.toml` 未指定 `[global].port` 时继续使用 5700。显式传入 `daemon --port` 会覆盖配置。新版服务的启动和健康检查读取配置端口。迁移后如需改端口，请同步更新反向代理或防火墙规则。

安装后可在管理面板申请同一主次版本系列的补丁升级。程序从官方 GitHub Releases 下载对应架构的包，并用内置的发布公钥验证签名。健康检查失败时自动回滚程序。配置、数据库和插件可按需从备份恢复。

### 自动更新与备份

在「通知与设置 → 更新与代理」中启用自动更新。默认关闭，开启后每 6 小时检查一次。请先配置通知渠道，以便收到人工确认提醒。只有官方单程序安装支持自动更新。

| 发现的版本 | 处理方式 |
| --- | --- |
| 同一系列的下一个补丁，发布者明确标记兼容、说明无风险提示且签名文件齐备 | 开启自动更新后提交升级，维护程序独立验签 |
| 跳过补丁、缺少兼容声明、说明提示破坏性变更或迁移 | 暂停自动更新，阅读说明后在面板确认具体版本 |
| 跨主版本或次版本，例如 0.3.x 到 0.4.x | 按发布说明由管理员操作，面板不跨系列安装 |

发布者确认无需额外操作且与上一补丁兼容后，可在 GitHub Release 正文中单独写一行 `<!-- checkin-hub:auto-safe -->`。请勿将标记放进代码块。该声明用于决定是否自动提交请求，安装时仍会对指定版本、架构和包摘要验签。兼容声明依赖发布者判断，无法保证发现所有不兼容改动。

面板手动和自动升级共用备份步骤。程序先为 SQLite 生成在线快照，再将配置、数据（包括任务、密钥和插件状态）及插件目录打包为高压缩率的 `.tar.gz`，保存在配置的 `data_dir/update-backups/`。备份失败会停止本次升级。需预留数据库快照、压缩包和升级包的空间。备份期间请避免同时修改配置、插件或订阅。

- 默认保留最近 3 份，可选保留 1–30 份或 1–365 天。新归档写入成功后才清理旧备份，按天保留也在此时清理。
- **压缩包包含解密密钥，未额外加密。** 请限制目录访问，异地存放时另行加密。不要将备份放在可公开访问的目录。
- 恢复时先停服，另存现有文件，再把可信归档解压到空的私有目录。将 `config.toml`、`data/` 和 `plugins/` 分别恢复到实际配置路径。数据库与 `secrets.key` 必须来自同一份备份，勿混入旧 WAL 或 SHM 文件。恢复原服务账户权限和兼容的程序版本后再启动。程序回滚不会自动还原数据。
- 首次从尚无此功能的旧面板升级、手工替换可执行文件或容器时，请自行备份。

### 发布签名

发布者可在可信设备上生成 usign 密钥：

```sh
usign -G -s release.sec -p release.pub
```

将 `release.sec` 全文存入 Actions Secret `CHECKIN_RELEASE_SIGNING_KEY`，将 `release.pub` 两行全文存入 Actions Secret `CHECKIN_RELEASE_PUBLIC_KEY`。未设置同名公钥 Secret 时使用 Actions 仓库变量 `CHECKIN_RELEASE_PUBLIC_KEY`。Linux 标签发布在上传前检查主程序是否嵌入公钥。签名作业核对本次构建产物摘要，签名后使用同一公钥验签。缺少私钥或验签失败时停止上传签名。

本地编译可运行 `cargo build --release`，Linux 产物为 `target/release/sichen`。自行发布时须在构建环境设置同一份公钥并用对应私钥签署发布包，方可使用面板升级。

## 0.3.1 插件网络权限

每个 JavaScript 入口都要在头部用一行 `// @domains` 声明网络访问范围。无需联网的插件使用 `// @domains none`。多个域名用英文逗号分隔，每个入口最多 64 个。普通域名仅匹配自身，`*.smzdm.com` 匹配任意深度的子域。请求仅支持 HTTP 和 HTTPS，重定向到的域名也必须在声明范围内。

升级后可在面板重新同步已有订阅，并按提示审核待授权的域名。自行维护的插件需要为入口补上声明。使用 `plugin add` 安装时，终端会列出所有请求访问的域名，输入 `yes` 后才会写入脚本。

### 订阅自动同步

订阅表单中的「每 24 小时自动同步」默认关闭。开启后，已授权的同来源插件可在域名声明不变或减少时自动更新。手动同步沿用同一规则。新增插件、变更来源或新增域名声明（包括通配符和重新加入已移除的域名）需要授权。自动同步遇到待授权插件时，系统发送通知，订阅状态显示「待授权」。打开「订阅管理」，点击「审阅并同步」，逐项确认需要授权的插件。同步更新已有订阅任务时会保留已设置的执行时间。

## 任务通知与定时失败重试

每个任务可独立设置成功和失败通知，两项默认开启。默认关闭重试。需要重试时，填写 1 到 10 次追加重试和 5 段或 6 段的重试 Cron，例如 `*/15 * * * *` 表示每 15 分钟有一个重试时间点。只有定时执行失败才会触发重试，只会安排在下一次正常计划时间之前。通知按最终结果发送，任务列表显示下一次重试时间及已重试次数。重试可能重复执行任务，请确认任务能承受重复执行的影响。订阅任务的来源由订阅同步设置，可在任务编辑页查看。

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
./sichen --run-as 10001:10001 -c config.toml daemon --host 127.0.0.1 --port 5700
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

如采用 [docker-compose.yml](docker-compose.yml)，先准备 `./config.toml`、`./data` 和 `./plugins`。新安装可复制 `config.example.toml`，避免覆盖原配置。上述容器部署中的镜像通过启动参数指定监听 5700，优先于模板端口。容器使用 UID/GID 10001，须能读取配置和读写这两个目录。在主机端只对该服务的专用目录授权，不要开放全局写权限。确认后执行 `docker compose up -d`。默认仅在本机发布端口，远程管理请使用 SSH 隧道或可信的 HTTPS 反向代理。

### 方式 2：二进制压缩包运行（OpenWrt / Linux / Windows）

从 Releases 下载对应平台压缩包并解压。首次运行前可编辑 `config.example.toml`，然后运行附带的启动脚本。脚本只在 `config.toml` 尚未存在时复制模板：

- **Linux / OpenWrt**：`./start.sh`
- **Windows**：双击 `start.bat` 进入托盘模式。关闭或最小化日志窗口后，服务继续运行。再次启动会显示原窗口。

在 Windows 通知区域找到蓝色时钟图标（可能在隐藏图标中）。双击打开本机面板，右键可显示运行日志、切换「开机启动」或退出面板服务。开机启动默认关闭，开启后仅在当前用户登录时静默启动，不需要管理员权限。移动或删除程序前请先取消勾选。

托盘模式也可通过 `sichen.exe tray` 启动，添加 `--silent` 可隐藏初始窗口。托盘模式使用程序所在目录作为工作目录，沿用原有的配置端口和监听地址。需要前台控制台时，继续使用 `sichen.exe -c config.toml daemon`，按 Ctrl+C 停止。

启用示例端口后，浏览器访问 `http://127.0.0.1:5701`。首次打开需读取本机数据目录内的 `setup-code` 文件（默认 `data/setup-code`），再设置管理员账号与密码。初始化完成后该码失效。

### CLI 常用命令

```bash
# 生成示例配置
./sichen init

# 查看已安装的 JS 插件
./sichen plugin list

# 手动跑一次指定任务（--no-notify 调试时不发推送）
./sichen run <任务名> --no-notify

# 查看任务列表和下次执行时间
./sichen list

# 常驻运行（带 Web UI，端口读取配置）
./sichen -c config.toml daemon
```

从远程安装单个插件：

```bash
./sichen plugin add https://raw.githubusercontent.com/<user>/<repo>/main/plugins/foo.js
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

可在面板「设置 → 通知设置」配置 Bark、企业微信、钉钉、Telegram、PushPlus、Server 酱和通用 Webhook 等渠道。

旧版 TOML 的 `[[tasks]]` 仅在数据库任务表为空时导入，不会覆盖面板中已有的任务。运行时仍会从匹配的 TOML 任务读取账户、工作目录和任务专属环境变量，并用本地启用的任务配置校验外部命令授权。旧版 `[notify]` 配置在数据库尚无通知设置时初始化通知渠道，之后优先使用面板保存的设置。迁移时请保留仍在使用的旧配置和数据库。

旧版 `[global]` 中的 `default_jitter_secs` 和 `timeout_secs` 分别为未指定随机延迟和执行超时的 TOML 任务提供默认值（120 秒和 60 秒）。面板中新建或编辑的任务使用各自保存的设置。

## 编译与发布

本地编译：

```bash
cargo build --release
```

仓库里配了 GitHub Actions（`.github/workflows/release.yml`），推 `v*` tag 会自动静态编译以下目标并上传到 Releases：
- `x86_64-unknown-linux-musl`
- `aarch64-unknown-linux-musl`
- `armv7-unknown-linux-musleabihf`（OpenWrt）

## 许可协议

Copyright (c) 2026 SamProjects

本项目采用 [MIT-No-Claude License 2.0 草案（MNC-2.0）](LICENSE)，标识为 `LicenseRef-MIT-No-Claude-2.0`。源码可查阅，该许可不属于 OSI 批准的开源许可证。未经版权持有人事先书面授权，禁止将本项目用于 Claude，包括 Claude Code、API 及第三方集成。授权范围和再分发条件请参阅许可全文第 3、5、8 节。

本次变更不追溯已按 MIT 许可分发的旧副本。第三方组件沿用各自许可。[协议模板来源](https://github.com/Lucas8888-admin/MIT-No-Claude/blob/main/LICENSE)。

## 0.2.0 升级说明

- 停止旧服务后备份整个数据目录和配置文件。首次启动会把旧版 `store.json` 的键值导入 SQLite 一次，旧文件保留作备份。升级后缓存写入 `checkin.db`。回滚时恢复升级前的数据目录。
- 旧管理员首次登录后密码摘要会升级。修改密码会注销其他会话。请仅在可信网络初始化面板，并通过 HTTPS 反向代理访问。内置 HTTP 服务使用 HTTP/1.1。
- 插件应在前 35 行用 `// @fields A, B` 声明需要的全局环境变量。旧插件缺少声明时需要更新。配置文件的任务名称、类型、插件与命令须与数据库匹配才能关联私有账号、工作目录及任务环境。仅安装可信插件。
- 手动与定时任务共享 2 个执行槽位，最多保留 128 个不同任务的执行或等待状态。已有执行时跳过同任务的再次触发。每个服务最多同时处理 20 个 HTTP 连接，额外请求在系统连接队列等待。错过的时间点不逐个重放。
- QuickJS 每个运行时的堆上限为 4 MiB、栈上限为 256 KiB，HTTP 解压响应最多 1 MiB。外部命令标准输出和标准错误各限 64 KiB。请根据设备能力控制数据量和外部命令的资源使用。
- 在 `[global]` 设置 `max_log_entries = 2000` 可按小时分别保留最近 2000 条执行与登录日志。设为 0 或省略时不自动删除。
- Linux 本地压测可执行 `python3 tests/load.py target/release/sichen 128`。脚本在临时目录中创建账号和示例任务，验证运行成功数，并检查服务进程的 VmHWM 是否低于 10240 KiB。结果取决于构建目标与负载，不包括子进程、内核连接队列或外部站点。
