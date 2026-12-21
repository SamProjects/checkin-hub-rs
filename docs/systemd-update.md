# 在 Linux systemd 上安装与启用面板升级

从官方发布页下载对应架构的 Linux 包，以 root 在私有目录解压，例如 /root/checkin-release。新部署在解压目录运行：

```sh
sudo ./install.sh
```

安装器将面板放在 `/opt/checkin-hub-rs/bin/checkin-hub-rs`，将
`checkin-updater` 放在 `/opt/checkin-hub-rs`，并注册 systemd 服务和升级定时器。
面板与升级器使用不同的非 root UID 和 GID。面板只向升级收件箱写入请求，
升级器校验官方发布签名后更新面板程序。默认监听 5700 端口，仅需本机访问时可添加
`--host 127.0.0.1`。

```sh
systemctl status checkin-hub-rs.service
systemctl list-timers checkin-hub-rs-update.timer
journalctl -u checkin-hub-rs-update.service
```

## 从旧版迁移

迁移前停止旧服务，备份配置、完整数据目录和插件。旧版单程序布局使用
`/opt/checkin-hub-rs/checkin-hub-rs` 和 `install-systemd-update.sh`
部署的升级助手，已安装的助手仍可使用原流程。首次改用双程序布局时，请由管理员在新发布包解压目录手动运行
`sudo ./install.sh`，以注册两个独立身份并更新服务定义。现有配置及其路径保留。
配置指定的数据和插件目录应归同一非 root UID/GID 所有，权限为 0700。
如需指定账户 ID，可加 `--service-ids UID:GID --update-ids UID:GID`，
使用两组不同且未被其他服务占用的数字。

迁移后检查面板能读取已有数据、执行插件，并在「设置 → 更新与代理」读取升级状态。
升级器只接受符合版本要求且通过内置公钥验签的官方安装包。
如果仍使用旧版布局，旧助手的管理和卸载应使用原安装脚本。
