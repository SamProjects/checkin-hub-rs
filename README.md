# 司辰面板

用来定时签到、运行脚本和备份。支持 Windows、Linux 和 OpenWrt。

## 安装

在 [GitHub Releases](https://github.com/SamProjects/sichen/releases/latest) 下载对应系统和架构的 `sichen-` 压缩包，解压后启动。

- **Windows**：双击 `start.bat`。关闭日志窗口后面板会继续运行。右键托盘图标可以打开面板、设置登录时启动或退出。
- **Linux / OpenWrt**：在解压目录运行 `./start.sh`。需要注册为系统服务时，以 root 运行 `./install.sh`。安装后由专用账户运行面板。[systemd 安装说明](docs/systemd-update.md)
- **Docker**：使用仓库中的 [docker-compose.yml](docker-compose.yml)。先将 `config.example.toml` 复制为 `config.toml`，创建 `data` 和 `plugins` 目录，并确保容器账户（UID/GID 10001）可以读取配置、写入这两个目录。运行 `docker compose up -d`。

## 第一次登录

1. 打开 `http://127.0.0.1:5701`。如果面板装在路由器或服务器上，把 `127.0.0.1` 换成设备地址。仓库提供的 Docker 配置仅供宿主机访问，端口为 `5700`。
2. 打开数据目录里的 `setup-code` 文件（默认是 `data/setup-code`），在页面填入初始化码。
3. 设置自己的管理员用户名和密码。

要修改端口，编辑 `config.toml` 里的 `[global].port`，然后重启。旧安装没有这项配置时使用 `5700`。

## 添加签到或脚本任务

1. 在「订阅管理」添加 [司辰插件仓库](https://github.com/SamProjects/checkin-hub-rs-plugins)，同步并按提示确认插件需要访问的域名。
2. 按插件说明，在「环境变量」填写所需的 Cookie 或 Token。
3. 到「定时任务」找到同步进来的任务，先点「运行」检查结果。想每天凌晨执行，就编辑任务，将 Cron 改为 `0 0 * * *`。表单会预览接下来 10 次运行时间。

自己的脚本可以在「脚本管理」添加，再到「定时任务」新建任务。需要推送时，在「通知与设置」配置渠道，并在任务里选择成功或失败时通知。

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
