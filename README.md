# 司辰面板

用来定时签到、运行脚本和备份。支持 Windows、Linux 和 OpenWrt。

## 安装

在 [GitHub Releases](https://github.com/SamProjects/sichen/releases/latest) 下载对应系统和架构的 `sichen-` 压缩包，解压后启动。

- **Windows**：双击 `start.bat`。关闭日志窗口后面板会继续运行。右键托盘图标可以打开面板、设置登录时启动或退出。
- **Linux / OpenWrt**：在解压目录运行 `./start.sh`。需要注册为系统服务时，以 root 运行 `./install.sh`。安装后由专用账户运行面板。[systemd 安装说明](docs/systemd-update.md)
- **Docker**：使用仓库中的 [docker-compose.yml](docker-compose.yml)。先将 `config.example.toml` 复制为 `config.toml`，创建 `data` 和 `plugins` 目录，并确保容器账户（UID/GID 10001）可以读取配置、写入这两个目录。运行 `docker compose up -d`。

## 第一次登录

在设备本机打开 `http://127.0.0.1:5701`，直接设置管理员用户名和密码。Docker 示例使用 `5700`。

路由器或远程服务器可先运行 `ssh -L 5701:127.0.0.1:5701 用户名@设备地址`，再在自己的浏览器打开本机地址注册。注册完成后，可以用设备地址登录。请先完成注册再配置反向代理。

要修改端口，编辑 `config.toml` 里的 `[global].port`，然后重启。旧安装没有这项配置时使用 `5700`。

## 添加签到或脚本任务

1. 在「订阅管理」添加 [司辰插件仓库](https://github.com/SamProjects/checkin-hub-rs-plugins)，同步并按提示确认插件需要访问的域名。
2. 按插件说明，在「环境变量」填写所需的 Cookie 或 Token。
3. 到「定时任务」找到同步进来的任务，先点「运行」检查结果。想每天凌晨执行，就编辑任务，将 Cron 改为 `0 0 * * *`。表单会预览接下来 10 次运行时间。

自己的脚本可以在「脚本管理」添加，再到「定时任务」新建任务。需要推送时，在「通知与设置」配置渠道，并在任务里选择成功或失败时通知。

外部程序任务由本机配置授权。Linux 使用面板的低权限账户执行，Windows 请用普通用户权限启动面板。外部程序仍能访问该账户有权访问的文件，请只运行可信程序。

### Linux 外部程序文件隔离

在 `config.toml` 的 `[global]` 下添加 `exec_file_sandbox = true`，重启后生效。需要 Linux 内核启用 Landlock ABI 3 或以上。不支持时该外部任务会报错。已有安装默认沿用原来的执行方式。

启用后，外部程序仍可联网。文件只读范围包括程序本身、系统程序和库、DNS 配置及系统证书。面板数据、插件目录以及其他文件不在允许范围内。任务读不了的脚本依赖文件或本地缓存需要调整任务写法。请将面板配置放在系统程序目录之外。

## 备份和升级

- **备份**：在「定时任务」新建任务，执行引擎选「系统备份」，勾选要备份的内容和目标。要备份到网盘，先在「通知与设置 → 备份存储」添加账户。[备份与恢复说明](docs/cloud-backup.md)
- **Linux / OpenWrt 更新**：在「通知与设置 → 更新与代理」检查更新。面板支持在线升级的安装会在升级前备份。手动更新时先停服务并备份 `config.toml`、完整数据目录和插件目录。
- **Windows 更新**：从托盘退出，再替换 `sichen.exe` 和 `start.bat`。用原目录的启动脚本重新启动。

## 常用命令

在程序目录执行。Windows 将 `./sichen` 换成 `sichen.exe`。

```sh
./sichen --help
./sichen list
./sichen run 任务名称 --no-notify
./sichen -c config.toml daemon
```

## 许可

Copyright (c) 2026 SamProjects

本项目采用 [MIT-No-Claude 2.0 草案](LICENSE)。未经版权持有人事先书面授权，禁止将本项目用于 Claude。
