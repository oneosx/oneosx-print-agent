# 服务器模式

[English](server.md) | [简体中文](server.zh-CN.md)

`oneosx-print-server` 是不带桌面界面的混沌打印助手，适合放在树莓派、NAS 或局域网服务器上，作为整个局域网的打印服务器。它和桌面版用同一个核心：同样的任务模型、打印机、HTTP 接口和蓝牙接入；管理改在浏览器里进行，用管理员密码保护。

## 系统要求

- Linux，x64 或 ARM64，glibc 2.35 及以上：Debian 12、Ubuntu 22.04 及以上、64 位树莓派 OS（Bookworm 及以上）。
- 系统打印机走 CUPS（`sudo apt install cups`）。只用网络打印机（RAW、IPP）时不需要 CUPS。
- 打印 HTML 需要 Chromium、Chrome 或 Edge，见 [HTML 打印](#html-打印)。
- 蓝牙接入需要 BlueZ，见 [蓝牙](#蓝牙)。

## 安装

1. 从 [Releases](https://github.com/oneosx/oneosx-print-agent/releases) 下载对应架构的 `oneosx-print-server-<版本>-linux-x64.tar.gz` 或 `-linux-arm64.tar.gz`，用发布页的 `SHA256SUMS` 校验：

   ```bash
   sha256sum --ignore-missing -c SHA256SUMS
   tar xzf oneosx-print-server-*-linux-*.tar.gz
   ```

2. 建一个专用账号，安装程序和服务：

   ```bash
   sudo useradd --system --no-create-home --shell /usr/sbin/nologin oneosx-print
   sudo install -m 0755 oneosx-print-server /usr/local/bin/
   sudo install -m 0644 oneosx-print-server.service /etc/systemd/system/
   sudo systemctl daemon-reload
   sudo systemctl enable --now oneosx-print-server
   ```

服务以 `oneosx-print` 账号运行，数据放在 `/var/lib/oneosx-print-server`，端口固定为 19100。服务开机自动启动，异常退出 5 秒后自动重启。

不想装成服务时，也可以直接运行 `./oneosx-print-server`：数据放在 `~/.config/oneosx-print-server`；程序旁边有 `data/` 目录时改用它（和桌面版的便携模式一样）。

命令行参数：

| 参数 | 说明 |
| --- | --- |
| `--data-dir DIR` | 数据目录 |
| `--port N` | 只监听这个端口。省略时用 19100–19109 中第一个空闲的 |
| `--tls-cert PEM --tls-key PEM` | 改用 HTTPS，见 [HTTPS](#https) |
| `reset-password` | 清除管理员密码，见 [忘记密码](#忘记密码) |

服务器模式下局域网访问始终开启，不能关闭。

## 首次设置

第一次启动时还没有管理员密码，程序在日志里打印一个 8 位设置码，每次启动都会换一个：

```bash
journalctl -u oneosx-print-server | grep 'setup code'
```

在局域网里任意一台电脑上用浏览器打开 `http://<服务器地址>:19100/`（会跳到 `/admin/`），输入设置码和新的管理员密码（至少 8 个字符）。设置完成后设置码作废，以后用密码登录。

- 登录在 12 小时没有操作后失效。
- 同一个地址一分钟内输错 5 次密码或设置码，之后一分钟内的尝试一律拒绝（`rate_limited`）。
- 在“设置”里可以修改管理员密码，修改后其他已登录的浏览器全部退出。

## 管理界面

`/admin/` 就是桌面版的界面：打印机、任务、授权、设备、日志和设置都在这里管理，状态实时更新。和桌面版的区别：

- 没有开机启动、托盘这类桌面功能；服务由 systemd 管理。
- 局域网访问不能关闭。
- 测试标签的标题是 `oneosx`，不随界面语言变化。
- 模板设计器可以用，但网页不能请求设计（`POST /api/v1/design` 返回 `design_unavailable`）：服务器上没有人在设计器前等着。
- 任务的发送内容和导出的模板由浏览器直接下载，不弹保存对话框。

手机配对页仍在 `/m/`。

## 接入方式

- **手机和其他设备**：在管理界面“设备”里生成配对码，设备用配对得到的令牌访问 `http://<服务器地址>:19100`（见 [sdk.md](sdk.zh-CN.md)）。
- **网页（JS SDK）**：按来源授权只接受在运行助手的这台机器上发起，所以其他电脑上的网页同样用配对令牌接入。
- **蓝牙**：见下文。
- **云端中转**：在“设置”里填中转服务地址，外网的业务系统和手机经中转下发任务，见 [relay.md](relay.zh-CN.md)。
- **手机系统打印**：在打印机菜单里打开“共享到局域网”，iPhone（AirPrint）和安卓（Mopria）就能直接找到这台打印机。需要局域网里的 mDNS（5353/UDP）可达。
- **旧软件**：添加“虚拟网络打印机”，旧软件按“网络打印机 IP + 端口”把原始指令发到服务器。端口不能和服务端口相同；Linux 上 1024 以下的端口需要额外权限，用 9100 这类 1024 以上的端口即可。

## 打印机

- **系统打印机**：服务列出本机 CUPS 里的打印队列。先用 CUPS 添加打印机（`http://localhost:631` 或 `lpadmin`），助手会自动发现，不需要重启。
- **网络打印机**：在管理界面里添加 RAW（9100 端口）或 IPP 打印机，打印机不需要在 CUPS 里安装驱动。
- **其他电脑上的打印机**：粘贴另一台电脑（或另一台服务器）助手的配对链接，勾选它的打印机。任务转给那台助手出纸。

## HTML 打印

HTML 任务用无界面的 Chromium、Chrome 或 Edge 转成 PDF。服务启动时在 `PATH` 里查找 `chromium`、`chromium-browser`、`google-chrome-stable`、`google-chrome`、`microsoft-edge-stable`、`microsoft-edge`，有多个时优先用非 Snap 安装的那个，日志里会写明用的是哪个。

| 系统 | 安装 |
| --- | --- |
| 树莓派 OS、Debian | `sudo apt install chromium` |
| Ubuntu x64 | Google Chrome 或 Microsoft Edge 的 `.deb` 包 |
| Ubuntu ARM64 | 系统自带的 Snap 版 Chromium，限制见下 |

Ubuntu 的 `chromium`（Snap 包）只在用普通登录用户直接运行 `oneosx-print-server` 时可用：Snap 浏览器的配置目录必须放在该用户的 `~/snap/chromium/common/` 下。按上文装成 systemd 服务时，服务账号没有主目录，请改装 `.deb` 版浏览器（如 Google Chrome）。

装好浏览器后重启服务：`sudo systemctl restart oneosx-print-server`。

没有可用的浏览器时，HTML 任务在提交时就被拒绝，错误码 `html_unavailable`；PDF、图片、标签和原始指令不受影响。

每个 HTML 任务启动一个独立的浏览器进程，通过管道（DevTools 协议）把页面交给它、取回 PDF，不经过临时文件；浏览器使用一次性的配置目录，任务结束后删除。页面只能用内联内容和 `data:` 地址，页面发起的请求一律被拦截；浏览器的网络流量都被指向一个不存在的代理，域名一律解析失败，不会访问网络。超时的浏览器进程会被结束。渲染失败时，任务错误里只带浏览器日志中的 `ERROR` 行。

## 蓝牙

服务器可以像桌面版一样作为蓝牙外设接收任务（协议见 [bluetooth.md](bluetooth.zh-CN.md)，Linux 的细节见其中的 Linux 一节）。需要：

- 蓝牙适配器支持低功耗（BLE）外设模式。
- BlueZ 5.62 及以上，`bluetooth.service` 在运行（`sudo apt install bluez`，树莓派 OS 自带）。助手通过系统 D-Bus 使用 BlueZ，不需要额外权限。
- 多数发行版允许任何用户通过 D-Bus 使用 BlueZ。日志里出现 D-Bus 权限错误时，把服务账号加入 `bluetooth` 组，然后重启服务：

  ```bash
  sudo usermod -aG bluetooth oneosx-print
  sudo systemctl restart oneosx-print-server
  ```

- 配对：服务器版自己担任蓝牙配对代理，不需要另外安装或运行配对程序。开启蓝牙后，助手在广播期间让适配器保持可配对；手机第一次发送请求时，系统自动完成无需确认码的配对（Just Works），只接受正连接在这个适配器上的设备。关闭蓝牙或退出时，助手恢复适配器原来的可配对设置。这一步只建立加密链路，手机仍要用助手里生成的配对码换取令牌才能提交任务。
- 如果系统里已经运行了别的配对代理（如 `bt-agent`），助手启动后会接替它成为默认代理，助手停止后原来的代理恢复生效。

然后在管理界面“设置”里打开蓝牙接入。状态显示“不可用”时，日志里有具体原因。

Linux 上同一时间只服务一台蓝牙设备。

## HTTPS

默认是 HTTP，管理员密码和登录凭据在局域网里明文传输。网络不可信时请启用 HTTPS：准备 PEM 格式的证书链（服务器证书在前）和私钥，让服务账号能读到：

```bash
sudo install -d -m 0750 -g oneosx-print /etc/oneosx-print-server
sudo install -m 0640 -g oneosx-print cert.pem key.pem /etc/oneosx-print-server/
sudo systemctl edit oneosx-print-server
```

在打开的编辑器里写入：

```ini
[Service]
ExecStart=
ExecStart=/usr/local/bin/oneosx-print-server --data-dir /var/lib/oneosx-print-server --port 19100 --tls-cert /etc/oneosx-print-server/cert.pem --tls-key /etc/oneosx-print-server/key.pem
```

保存后 `sudo systemctl restart oneosx-print-server`。启用后所有接口（管理界面、打印接口、手机页）都只走 HTTPS，登录 Cookie 带 `Secure` 标记。证书需要被访问它的浏览器和设备信任（自签证书要先导入）。

## 忘记密码

```bash
sudo -u oneosx-print oneosx-print-server reset-password --data-dir /var/lib/oneosx-print-server
sudo systemctl restart oneosx-print-server
journalctl -u oneosx-print-server | grep 'setup code'
```

用服务账号执行（`sudo -u oneosx-print`），否则密码文件会变成 root 所有，服务读不到。重启后按[首次设置](#首次设置)重新设置密码。

## 备份和迁移

数据目录（默认 `/var/lib/oneosx-print-server`）就是全部状态：

| 文件 | 内容 |
| --- | --- |
| `config.json` | 设置、网络打印机、打印机档案、已授权的来源和设备 |
| `server.json` | 管理员密码的 Argon2id 哈希（只有服务账号可读） |
| `logs/` | 按天滚动的日志，保留 7 天 |

```bash
sudo systemctl stop oneosx-print-server
sudo tar czf oneosx-print-server-backup.tar.gz -C /var/lib oneosx-print-server
sudo systemctl start oneosx-print-server
```

恢复时停服务，把目录解压回原位（保持 `oneosx-print` 所有、权限 0700），再启动。

## 升级和卸载

升级：停服务，用新版本覆盖 `/usr/local/bin/oneosx-print-server`，再启动。数据目录不用动。

卸载：

```bash
sudo systemctl disable --now oneosx-print-server
sudo rm /etc/systemd/system/oneosx-print-server.service /usr/local/bin/oneosx-print-server
sudo rm -r /var/lib/oneosx-print-server   # 同时删除配置和密码
sudo userdel oneosx-print
```
