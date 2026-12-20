# 在 Linux systemd 上启用面板升级

主程序应已安装在 `/opt/checkin-hub-rs/checkin-hub-rs`，并由现有的
`/etc/systemd/system/checkin-hub-rs.service` 启动。服务应使用非 root
账户运行，健康检查地址须可从本机访问
`http://127.0.0.1:5700/api/auth/status`。升级助手会通过 systemd 重启该服务。

安装前请准备 `/usr/bin/jq`、`usign`、`curl`、`flock`、`sha256sum`、
`tar`、`timeout`、`sync` 和 `logger`。将同一发行版本的
`install-systemd-update.sh` 和 `openwrt-update.sh` 放在同一受
root 控制且其他用户不可写的目录。程序、服务文件和安装路径须由
`root:root` 所有，并且其他用户不可写。

```sh
sudo ./install-systemd-update.sh
```

收件箱默认使用 UID 和 GID `10001:10001`。如果应用服务运行账户不同，
将实际的数字 UID 和 GID 作为参数传入。

```sh
sudo ./install-systemd-update.sh 10002 10002
```

安装器从当前程序的 `--print-update-key` 读取发行公钥，用 `usign -F`
验证并显示指纹。首次安装将公钥固定到
`/opt/checkin-hub-rs/.upgrade/release.pub`。已有公钥与程序公钥不同时会中止安装。

`checkin-hub-rs-update.timer` 每分钟触发独立的 oneshot 服务。升级助手
读取面板提交的请求，并在断电重启后检查未完成的事务。可查看定时器和执行日志。

```sh
systemctl list-timers checkin-hub-rs-update.timer
journalctl -u checkin-hub-rs-update.service
```

卸载时停用定时器并删除升级助手和升级服务定义。应用服务、已固定的公钥、
收件箱及状态保留。如果有升级正在执行或事务尚未恢复，安装器会提示稍后重试。

```sh
sudo ./install-systemd-update.sh --uninstall
```
