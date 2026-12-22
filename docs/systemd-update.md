# 在 Linux systemd 上安装与启用面板升级

从官方发布页下载对应架构的 Linux 包，以 root 在私有目录解压，例如 `/root/checkin-release`。新部署请先编辑解压目录的 `config.example.toml`，然后在解压目录执行安装命令。

```sh
sudo ./install.sh
```

安装器将程序放在 `/opt/checkin-hub-rs/bin/checkin-hub-rs` 并注册面板服务与更新定时器。面板以非 root 服务 UID/GID 运行，使用配置指定的数据与插件目录。systemd 定期检查面板提交的升级请求，发现待处理请求时才下载。更新使用同一程序的维护命令，以非 root 服务身份下载，以管理员权限核对签名并替换主程序。

新安装的配置示例使用 5701 端口。仅需本机访问时可添加 `--host 127.0.0.1`。旧配置没有 `[global].port` 时继续使用 5700，显式的 `daemon --port` 参数优先。

```sh
systemctl status checkin-hub-rs.service
systemctl list-timers checkin-hub-rs-update.timer
journalctl -u checkin-hub-rs-update.service
```

## 从旧版迁移

先停止旧服务，再备份配置、完整数据目录（含 `secrets.key`）和插件。从旧双程序布局切换到新版单程序布局时，请由管理员在新版发布包解压目录执行一次 `sudo ./install.sh`，更新服务定义。安装器保留已有配置和数据。配置指定的数据和插件目录应归同一非 root UID/GID 所有，权限为 0700。需要指定服务账户 ID 时可加 `--service-ids UID:GID`。

迁移后检查面板能读取已有数据、执行插件，并能在「设置 → 更新与代理」读取升级状态。面板升级接受同一主次版本系列的新补丁版本，使用程序内置公钥验证签名。健康检查失败时回滚主程序。配置、数据库和插件可按需从备份恢复。

如需修改端口，请修改 `config.toml` 的 `[global].port` 后重启面板服务，再检查面板和本地健康检查是否使用新端口，按需调整反向代理或防火墙。
