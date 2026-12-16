# checkin-hub-rs

用 Rust 写的轻量签到调度工具，打算用来替代青龙面板，主要跑在 ARMv7 OpenWrt 软路由和 Linux 服务器上。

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
  -p 5700:5700 \
  -v $(pwd)/data:/app/data \
  -v $(pwd)/plugins:/app/plugins \
  -e TZ=Asia/Shanghai \
  ghcr.io/samprojects/checkin-hub-rs:latest
```

或使用仓库里的 [docker-compose.yml](docker-compose.yml)：

```bash
docker compose up -d
```

### 方式 2：二进制压缩包运行（OpenWrt / Linux / Windows）

从 Releases 下载对应平台压缩包解压后，直接运行附带的启动脚本（首次会自动将 `config.example.toml` 复制为正式的 `config.toml`，后续升级不会覆盖你的配置）：

- **Linux / OpenWrt**：`./start.sh`
- **Windows**：双击 `start.bat`

启动后浏览器访问 `http://127.0.0.1:5700`，首次打开需设置管理员账号与密码。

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

export async function run(ctx) {
  const res = await ctx.http.get("https://example.com/api/checkin", {
    headers: { Cookie: ctx.account.cookie },
  });
  const data = res.json();
  return {
    ok: data.code === 0,
    summary: data.msg || "签到完成",
    details: "可选的补充详情",
  };
}
```

`ctx` 里提供的接口：
- `ctx.account`：`config.toml` 里当前账号的配置字段
- `ctx.http`：`get(url, opts?)`、`post(url, body, opts?)`、`request(opts)`，底层走 `reqwest + rustls`
- `ctx.crypto`：`md5`、`sha256`、`hmacSha256`、`base64Encode`、`base64Decode`、`urlEncode`、`urlDecode`
- `ctx.store`：`get(k)`、`set(k, v)`、`delete(k)`，落盘在 `data/store.json`，方便存刷新后的 token/cookie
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
