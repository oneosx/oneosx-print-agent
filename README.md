# oneosx-print-agent

Lightweight Rust desktop print agent: browsers and phones push jobs over the network or Bluetooth, and it prints them silently on label, waybill and document printers.

**混沌打印助手**是一个轻量的桌面打印助手：浏览器、手机和其他设备通过网络或蓝牙把打印任务推给它，它静默打到标签机、面单机或普通 A4 打印机上，不弹系统打印对话框。打印机可以装在本机，也可以是局域网里的网络打印机。

> **状态：开发早期。** M1–M7 的功能已经实现：Windows、macOS、Linux 桌面版和无界面服务器版；网页、手机（局域网或蓝牙）推送原始指令、标签、PDF、图片、HTML 和结构化模板任务，打到系统打印机（Windows 打印队列或 CUPS）、RAW TCP、IPP 或 BLE GATT 蓝牙打印机，并支持 AirPrint / Mopria 共享、云端中转和助手之间转发；每台打印机可校准，带可视化模板设计器和打印预览。还没有在真实 Windows 电脑、打印机和蓝牙设备上验收，也还没有正式版本。进度见[路线图](#路线图)。

## 能做什么

| 维度 | 支持范围 |
| --- | --- |
| 谁发起 | 网页业务系统（通过 JS SDK）；手机和其他设备（通过局域网或蓝牙）；其他助手和云端中转 |
| 打什么 | 标签和面单（TSPL、ZPL、ESC/POS、CPCL 原始指令，或结构化模板）；文档（PDF、图片、HTML），纸张从标签到 A4 |
| 打到哪 | 本机系统里已装驱动的打印机；在助手里添加的网络打印机（RAW TCP、IPP 或 BLE GATT 蓝牙打印机），本机不需要装驱动 |

## 设计目标

| 目标 | 做法 |
| --- | --- |
| 免安装 | 单个可执行文件，双击即用，不需要管理员权限，界面资源全部内嵌 |
| 静默打印 | 任何来源的任务都不弹打印对话框；纸张、方向、份数、双面等由任务参数决定 |
| 尺寸准确 | 默认按实际大小输出，不做隐式缩放，条码不重采样 |
| 结果可信 | 区分“系统打印队列已接收”和“已出纸”，重复请求不重复出纸 |
| 默认安全 | 网页来源需要在本机确认授权，设备访问需要令牌，管理操作不暴露到网络 |
| 现代化界面 | 桌面窗口 + 系统托盘，实时显示打印机状态、任务队列和日志；中英文跟随系统 |
| 开机启动 | 界面里一个开关，写入当前用户的启动项；程序被移动后自动修正路径 |

## 工作方式

```mermaid
flowchart LR
    subgraph src["任务来源"]
        web["网页业务系统<br/>JS SDK"]
        phone["手机和其他设备<br/>局域网 / 蓝牙"]
        relay["其他助手 / 云端中转"]
    end
    subgraph agent["打印助手（单个可执行文件）"]
        api["接入层<br/>HTTP · SSE · 蓝牙"] --> queue["任务队列<br/>每台打印机串行"]
        queue --> render["渲染<br/>HTML → PDF → 位图"]
        queue --> encode
        render --> encode["指令编码<br/>TSPL · ZPL · ESC/POS · CPCL"]
        render --> out
        encode --> out["输出通道"]
    end
    web --> api
    phone --> api
    relay --> api
    out --> sys["系统打印机<br/>已装驱动"]
    out --> net["网络打印机<br/>RAW TCP / IPP"]
```

任务走哪条路由内容类型和打印机类型共同决定：

- 原始指令原样送达，不经过渲染。
- 文档打到有驱动的打印机时，交给驱动排版输出。
- 文档打到没有驱动的网络标签机时，由助手渲染成位图，再编码成该打印机的指令。
- 文档打到 IPP 网络打印机时，打印机支持的格式直接发送，不支持的先渲染。

### 打印机从哪来

助手能用的打印机不限于本机系统里安装的那些：

- **系统打印机**：自动列出，不需要配置。用不上的可以在助手里删除：只是从助手里隐藏，系统里仍保留，随时可以恢复。
- **网络打印机**：在界面里填地址、端口和协议添加，或从局域网发现的结果里选。不需要在本机系统里安装，也不需要驱动。
- **其他电脑上的打印机**：粘贴另一台电脑助手的配对链接，勾选它的打印机即可。任务原样转给那台电脑的助手，由它按自己的打印机设置出纸，出纸结果同步回来。
- **蓝牙打印机**：BLE GATT 打印机可在“设备 → 添加设备 → 蓝牙打印机”里手动发现，选择服务和可写特征后添加。只支持 BLE GATT，经典蓝牙 SPP 不支持；详情和限制见 [BLE GATT 打印机](docs/ble-printer.md)。

每台打印机都有固定的 ID，可以设置别名、指令集、分辨率和默认纸张。提交任务时用 ID 指定打印机。

目标是覆盖常见的打印机：TSPL、ZPL、ESC/POS、CPCL 指令集的标签机和票据机，以及有系统驱动的 A4 打印机。M1 的验收设备是佳博 GP-1134T（TSPL，USB）。

### 浏览器静默打印

典型场景：管理后台 `https://oneosx.com/admin` 的订单页上有一个“打印面单”按钮，操作员点一下，面单直接从打印机出来，中间没有任何对话框。

1. 操作员的电脑上运行助手，后台页面引入 JS SDK（`sdk/js`，包名 `@oneosx/print-agent`，没有运行时依赖）。
2. 点击按钮时，页面通过 SDK 把任务发给本机的助手。支持原始指令（Base64 字节）、文本（按打印机编码转换，如 GBK）、标签模板，以及 PDF、PNG/JPEG 图片和自包含的 HTML；文档可以带纸张、方向、份数、双面、色彩、缩放、页码和纸盒参数。
3. 该网站第一次连接时，助手在桌面弹出确认，操作员同意后该来源进入白名单，以后不再询问。授权可以在“访问授权”页撤销。
4. 助手排队出纸，页面通过 SDK 拿到每个任务的结果。

```js
import { connect } from "@oneosx/print-agent";

const agent = await connect(); // 找到本机助手；网站首次连接时等待操作员在桌面上确认
const job = await agent.print({
  // printer 省略时用助手里设置的默认打印机；ID 来自 agent.printers()
  content: {
    type: "label",
    label: {
      widthMm: 100,
      heightMm: 150,
      title: "顺丰速运",
      barcode: { value: "SF1234567890" }, // 默认 Code 128，也可以 kind: "qrcode"
      lines: ["收件人：张三 13800138000", "地址：广东省深圳市南山区科技园"],
    },
  },
  idempotencyKey: order.id, // 重复点击不会重复出纸
});
await job.done(); // 已送达打印机返回任务记录；失败抛出带错误码的 PrintAgentError
```

`job.done()` 超时会先尝试取消任务：取消成功才报 `wait_timeout`；任务已经送出时继续等待真实结果，不会出现“报了失败却又打印出来”。错误码的完整列表见 `sdk/js/src/errors.ts`。

标签模板按打印机的分辨率排版：边距 3 mm，内置中文字体 `TSS24.BF2`，长行自动换行，放不下时报 `label_overflow`，不会悄悄截掉内容。

HTTPS 页面通常只能访问本机的助手，访问不了局域网里另一台电脑上的助手。打印机不在本机时有两种做法：网络打印机直接添加到本机助手；接在别的电脑上的打印机，添加为“其他电脑上的打印机”，由本机助手转发。

部分浏览器在网页首次访问本机服务时，会另外弹出一次浏览器自己的“本地网络访问”授权。

### 手机和其他设备

- **局域网**：在助手的“设置”里打开局域网访问（Windows 会弹一次防火墙授权），再到“访问授权”页点“配对新设备”，用手机扫二维码。配对后手机浏览器里的打印页面可以选打印机，填标签、发送 TSPL 指令或上传 PDF、图片和拍照打印，并实时看到任务状态。App 用配对得到的令牌直接调用接口。
- **蓝牙**：在“设置”里开启蓝牙后，助手作为蓝牙低功耗外设广播。Android 上的 Chrome、Edge 用 JS SDK 的 `connectBluetooth()` 连接（iOS 浏览器不支持 Web Bluetooth）；App 和小程序按 [docs/bluetooth.md](docs/bluetooth.md) 的协议接入。同样先配对再打印。蓝牙传输慢，适合标签和面单这类数据量小的任务。
- **云端中转**：助手主动连到中转服务，外网的业务系统后端和不在同一局域网的手机都能下发任务，无需打通网络。在“设置”里填中转地址，再在“配对新设备”里选“云端中转”扫码或复制链接。内容端到端加密，中转服务只转发密文。中转服务有两种部署方式：Rust 服务（`relay/`）和 Cloudflare Workers（`workers/relay/`），协议相同，见[云端中转](docs/relay.md)；后端接入见 [docs/sdk.md](docs/sdk.md)。
- **系统原生打印**：在打印机菜单里打开“共享到局域网”，iPhone、iPad、Mac（AirPrint）和安卓（Mopria）用系统自带的打印功能就能找到它。需要开启局域网访问。
- **旧软件**：添加“虚拟网络打印机”，在某个端口（默认 9100）接收原始指令，原样转给指定的打印机。只认“网络打印机 IP + 端口”的旧系统不用改。

新设备只能通过桌面界面生成的一次性配对码接入（10 分钟有效，只能用一次），配对过的设备可以随时撤销。

### 不在范围内

菜鸟、拼多多、抖音等电商平台的加密电子面单，只能由平台官方的打印组件解密和打印，本项目无法替代。本项目打印的是业务系统自己持有的面单内容，或承运商返回的 PDF、图片和原始指令。

## 路线图

### M0 工程基座

- [x] Cargo workspace、前端和 JS SDK 脚手架
- [x] CI：格式、静态检查、测试，覆盖 Windows、macOS、Linux；依赖许可证和安全公告检查
- [x] 发布流水线：CI 构建单文件，附校验和与构建来源证明
- [ ] 代码签名：有公开版本后申请，申请通过前的版本标为预发布
- [ ] 技术验证：各浏览器访问本机服务的行为、电脑作为蓝牙外设接收任务（Windows 下的文档打印用系统自带能力实现，已在 M2 完成）

### M1 原始指令与浏览器接入

- [x] 列出系统打印机，读取默认打印机和在线、暂停、缺纸等状态
- [x] 原始指令打印：文本（可指定编码）或 Base64 字节
- [x] 结构化标签模板：标题、条码（Code 128、二维码）、多行文本，按打印机 DPI 排版
- [x] 手动添加网络打印机（RAW TCP），接收原始指令和标签模板
- [x] 每台打印机独立的串行队列，任务可查询、可取消，支持幂等键
- [x] HTTP API、事件推送、访问令牌、网页来源授权
- [x] JS SDK
- [x] 手机端页面和二维码配对
- [x] 桌面界面：概览、打印机、任务、访问授权、日志、设置
- [x] 系统托盘、关闭即最小化到托盘、单实例、开机启动
- [x] 中文 / 英文界面，浅色 / 深色主题
- [ ] 在 Windows 10 / 11 和佳博 GP-1134T 上验收
- [ ] Windows 10 / 11 x64 单文件发布

### M2 文档打印

- [x] PDF、图片、HTML 打到系统打印机，覆盖 A4 和面单纸
- [x] 打印参数：纸张、方向、份数、双面、色彩、缩放、页码范围、纸盒
- [x] 查询打印机能力（支持的纸张、纸盒、双面、分辨率）
- [x] 跟踪系统打印队列里的任务，上报真实出纸结果
- [x] 手机端页面支持上传文件和照片打印
- [ ] 在 Windows 上用真实 A4 打印机验收文档打印

### M3 网络打印机与蓝牙接入

- [x] 文档渲染成位图后编码为 TSPL、ZPL、ESC/POS、CPCL，打到 RAW TCP 网络打印机；标签模板也支持这四种指令集
- [x] IPP / IPPS 网络打印机：免驱动打印 A4 等文档，打印机不支持的格式由助手渲染成 PWG 位图；IPPS 首次添加时记住证书
- [x] 打印机档案：指令集、分辨率、纸张（含连续纸）
- [x] 局域网设备发现（mDNS）
- [x] 蓝牙接入：手机和其他设备通过蓝牙把任务推给助手，分帧校验，和 HTTP 共用授权与队列
- [ ] 在真实 RAW / IPP 网络打印机和蓝牙设备上验收

### M4 全平台

- [x] macOS、Linux 的系统打印机（CUPS）：列表、状态、能力查询、文档打印、打印队列跟踪
- [x] Linux 桌面：HTML 渲染（WebKitGTK）、蓝牙接入（BlueZ）、托盘、开机启动；macOS 的 HTML 也按纸张分页
- [x] 发布流水线：Windows x64 / ARM64 单文件 exe；macOS 通用版 `.app`（Apple 芯片和 Intel），配好证书时自动签名并公证；Linux x64 / ARM64 AppImage（单文件，免安装）；服务器版压缩包
- [x] 无界面服务器版：在树莓派、NAS、服务器上作为局域网集中打印服务器运行，浏览器管理，管理员密码，可选 HTTPS，无头 Chromium 渲染 HTML，蓝牙配对无需桌面环境（见 [docs/server.md](docs/server.md)）
- [x] 界面 12 种语言：简体中文、繁體中文、English、日本語、한국어、Español、Français、Deutsch、Português (Brasil)、Русский、Tiếng Việt、Bahasa Indonesia；默认跟随系统，可手动切换
- [ ] 申请代码签名证书（Apple Developer ID、Windows），发布第一个正式版本
- [ ] 在真实设备上验收：Windows ARM64、树莓派、蓝牙手机

### M5 排版、模板与校准

- [x] 打印机校准：每台打印机单独设置上下左右偏移、缩放和旋转，标签机另设浓度和速度；所有任务自动套用，网页代码不用改
- [x] 自由排版标签：按毫米坐标放置文字（字号、粗细、换行、旋转）、一维码（Code 128、Code 39、EAN-13 等）、二维码（QR、DataMatrix、PDF417）、线框和图片；能用打印机原生指令的就用，否则渲染成位图
- [x] 模板和可视化设计器：拖拽设计，可以垫预印单据的照片对位置（套打）；网页只传模板和数据；模板是 JSON，可以导出，存在业务系统自己的后端
- [x] 打印预览：SDK 返回渲染好的页面图片，网页可以先预览再打印；任务页显示缩略图
- [x] 查看和下载任务生成的原始指令，便于排查问题
- [x] 不定长小票：按内容长度出纸后切纸
- [x] HTML 分页：长表格每页重复表头，页眉页脚带页码
- [x] SDK 多助手自动切换：本机助手不在时，自动改用局域网里的打印服务器

### M6 中转与手机原生打印

- [x] 助手之间转发任务：没接打印机的电脑通过本机助手打到另一台电脑的打印机，出纸结果同步回来
- [x] 云端中转：助手主动连出，外网业务系统和手机网页无需打通局域网即可下发任务。可自行部署的 Rust 中转服务（[docs/relay.md](docs/relay.md)）和 Cloudflare Workers 版（`workers/relay/`），内容端到端加密
- [x] 共享为 AirPrint / Mopria 打印机
- [x] 虚拟网络打印机：监听 RAW 端口，把收到的数据转给指定的打印机
- [ ] 在真实设备上验收：iPhone / 安卓系统打印、两台电脑之间转发、公网部署的中转服务

### M7 更多设备

- [x] 蓝牙打印机：BLE GATT 手动发现、选择服务和可写特征、探测后保存；走同一条任务队列，按设备支持的指令集输出。经典蓝牙 SPP 不支持（见 [BLE GATT 打印机](docs/ble-printer.md)）
- [ ] 在真实 BLE 打印机上验收

## HTTP API（草案）

`/api/v1` 在第一个正式版本发布前仍可能调整。默认监听 19100 端口，被占用时依次尝试到 19109，JS SDK 探测同一范围。默认只监听本机回环地址；在设置里打开局域网访问后监听所有网卡。

鉴权：
- 本机网页：按 `Origin` 判断，先调用 `POST /authorize` 由操作员在桌面确认。只接受来自本机的请求。
- 配对设备：`Authorization: Bearer <token>`，令牌由 `POST /pair` 用一次性配对码换取。
- 所有需要鉴权的接口都校验 `Host` 头，只接受 IP 地址和 `localhost`，防止 DNS 重绑定。

错误统一为 `{"error": {"code": "...", "message": "..."}}`，`code` 是稳定的错误码。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/api/v1/health` | 服务探活，只返回服务名称、版本和 API 版本，无需鉴权 |
| `POST` | `/api/v1/authorize` | 网页请求打印授权，等待操作员确认（最长 2 分钟） |
| `POST` | `/api/v1/pair` | 用配对码换取设备令牌 |
| `GET` | `/api/v1/printers` | 打印机列表及各自状态、指令集档案 |
| `GET` | `/api/v1/printers/{id}/capabilities` | 该打印机支持的纸张、纸盒、双面、色彩和分辨率 |
| `POST` | `/api/v1/jobs` | 提交任务：`raw`、`text`、`label`、`pdf`、`image` 或 `html`；文档可带 `options`（纸张、方向、双面、色彩、缩放、页码、纸盒）；可带份数、幂等键、文档名；`wait: true` 时等到任务结束再返回 |
| `GET` | `/api/v1/jobs` | 调用方自己最近的任务 |
| `GET` | `/api/v1/jobs/{id}` | 单个任务的状态 |
| `GET` | `/api/v1/jobs/{id}/thumbnail` | 任务首页缩略图（PNG），任务记录里的 `thumbnail` 为 `true` 时可用 |
| `GET` | `/api/v1/jobs/{id}/output` | 任务生成的原始指令或渲染结果（`output.kind` 决定内容），用于排查问题 |
| `DELETE` | `/api/v1/jobs/{id}` | 取消尚未送出的任务 |
| `POST` | `/api/v1/preview` | 按真实打印流程排版但不进队列、不出纸，返回每页的 PNG（`pdf`、`image`、`html`、`template`）；参数同 `/api/v1/jobs`，可带 `maxPages` |
| `GET` | `/api/v1/events` | 调用方任务和打印机状态的实时推送（SSE） |
| `POST` | `/api/v1/design` | 仅限已授权网页：在桌面版打开模板设计器（可带 `template`、`data`、`title`），等到用户保存后返回 `{"template": …}`；用户取消为 `design_canceled`，已有设计请求时为 `design_busy`，2 小时没保存为 `wait_timeout`，断开连接即结束设计；服务器版返回 `design_unavailable` |
| `GET` | `/m/` | 手机打印页面，无需鉴权，页面内完成配对 |
| `POST` | `/ipp/print/{id}` | 共享到局域网的打印机（AirPrint / Mopria，IPP Everywhere），只在局域网访问开启时对已共享的打印机应答 |

经云端中转时，同一组接口（不含 `authorize`、`pair`、`events`、`design`、缩略图和原始输出）由 SDK 加密后经中转服务送达，协议见 `crates/agent/src/relay/` 和 `sdk/js/src/relay.ts`，部署见 [docs/relay.md](docs/relay.md)。

任务状态：`queued` 排队 → `sending` 发送中 → `submitted` 已送达系统打印队列或打印机 → `printed` 已出纸；失败时为 `failed`、`canceled` 或 `expired`，并附错误码。系统打印机的任务在队列里时 `tracking: true`，`spooler` 字段实时显示队列状态（打印中、缺纸、已暂停等）；`submitted` 本身不代表已经出纸。直连打印机拿不到出纸结果，停在 `submitted`。

## 下载

在 [Releases](https://github.com/oneosx/oneosx-print-agent/releases) 页面下载，不需要安装，也不需要管理员权限：

| 系统 | 文件 | 用法 |
| --- | --- | --- |
| Windows x64 / ARM64 | `oneosx-print-agent-<版本>-windows-x64.exe` / `-windows-arm64.exe` | 放到任意文件夹，双击运行 |
| macOS（Apple 芯片和 Intel） | `oneosx-print-agent-<版本>-macos-universal.dmg` | 打开 DMG，把 `oneosx Print Agent.app` 拖进“应用程序”，推出 DMG 后双击打开 |
| Linux x64 / ARM64 | `oneosx-print-agent-<版本>-linux-x64.AppImage` / `-linux-arm64.AppImage` | `chmod +x` 后双击或在终端运行 |
| 服务器（Linux x64 / ARM64，无界面） | `oneosx-print-server-<版本>-linux-x64.tar.gz` / `-linux-arm64.tar.gz` | 见[服务器部署](docs/server.md) |
| 云端中转（Linux x64 / ARM64） | `oneosx-print-relay-<版本>-linux-x64.tar.gz` / `-linux-arm64.tar.gz` | 见[云端中转](docs/relay.md) |

每个版本附 `SHA256SUMS` 和构建来源证明，核对方法和代码签名状态见[发布说明](docs/release.md)。预发布版本可能未签名：Windows 第一次运行时 SmartScreen 会提示，点“更多信息”→“仍要运行”；macOS 会拦截未公证的程序，到“系统设置”→“隐私与安全性”底部点“仍要打开”。

## 系统要求

| 系统 | 要求 |
| --- | --- |
| Windows | Windows 10 / 11 x64，Windows 11 ARM64。界面和 HTML 渲染依赖 WebView2 运行时：Windows 11 自带，Windows 10 一般已随系统更新安装。PDF 由系统自带的 Windows.Data.Pdf 渲染 |
| macOS | macOS 11 及以上，Apple 芯片或 Intel。第一次使用蓝牙和局域网打印机时，系统会询问是否允许 |
| Linux 桌面 | x64 或 ARM64，glibc 2.35 及以上（Ubuntu 22.04、Debian 12、Fedora 36、Raspberry Pi OS Bookworm 64 位及以后）。AppImage 需要 FUSE 2（Ubuntu 22.04：`sudo apt install libfuse2`；24.04 起：`libfuse2t64`）。托盘图标需要桌面支持 AppIndicator（GNOME 要装 AppIndicator 扩展） |
| Linux 服务器 | x64 或 ARM64，glibc 2.35 及以上；HTML 任务需要本机装有 Chromium 或 Chrome。见[服务器部署](docs/server.md) |

- 走系统打印机时，打印机已添加到系统（Windows 装好驱动；macOS、Linux 在 CUPS 里有打印队列），并能在系统里打印测试页。
- 发送原始指令时，打印机处于对应的指令模式。
- 蓝牙接入需要电脑的蓝牙适配器支持外设模式；Linux 需要 BlueZ 5.62 及以上（Ubuntu 22.04、Debian 12、Raspberry Pi OS Bookworm 自带），见[蓝牙接入](docs/bluetooth.md)。
- 蓝牙打印机需要电脑的蓝牙适配器支持 BLE 中心角色；苹果电脑需要系统允许使用蓝牙。Linux 同样需要 BlueZ 5.62 及以上，见 [BLE GATT 打印机](docs/ble-printer.md)。

数据目录默认在当前用户的配置目录：Windows 为 `%APPDATA%\com.oneosx.printagent`，macOS 为 `~/Library/Application Support/com.oneosx.printagent`，Linux 为 `~/.config/com.oneosx.printagent`。可执行文件旁边有 `data` 文件夹时改用它，便于整体拷到 U 盘随身使用。目录里有配置 `config.json` 和按天滚动的日志 `logs/`（保留 7 天）。

## 技术栈

- 核心：Rust、tokio、axum
- 桌面外壳：Tauri 2（窗口、托盘、开机启动、单实例）
- 界面：TypeScript、React、Vite、Tailwind CSS
- 文档渲染：Windows 系统打印机上由 Windows.Data.Pdf 渲染 PDF，经 GDI 输出到驱动；macOS、Linux 上交给 CUPS；网络打印机上由 `hayro`（纯 Rust）按打印机分辨率把 PDF 渲染成位图；图片用 `image` 解码；HTML 先转成 PDF：桌面版用系统 WebView（WebView2、WKWebView、WebKitGTK），服务器版用无头 Chromium
- 网络打印机：RAW TCP；IPP 客户端自己实现，IPPS 用 `rustls`；设备发现用 `mdns-sd`
- 蓝牙：接入（手机推任务）在 macOS 用 CoreBluetooth，Windows 用 WinRT 的 GATT 服务端，Linux 通过 D-Bus（`zbus`）使用 BlueZ；蓝牙打印机（BLE GATT 中心角色）在 macOS、Windows 用 `btleplug`，Linux 直接通过 `zbus` 使用 BlueZ
- 系统打印：Windows 通过 `windows` crate 调用 winspool 和 GDI；macOS、Linux 用同一个 IPP 客户端直连本机 CUPS，不依赖 libcups
- 服务器版：同一个核心库，加管理接口（Argon2id 密码、会话 Cookie）和内嵌的同一套界面
- 浏览器接入：TypeScript 编写的 JS SDK

## 安全说明

助手监听本机和局域网端口，同一网络里的设备和本机打开的网页都可能访问它。

- 网页来源必须先在助手的桌面界面上确认授权，授权可以随时撤销。
- 服务器版的管理界面需要管理员密码。首次启动时日志里打印一次性设置码，用它设置密码；密码用 Argon2id 保存，登录失败有频率限制。局域网外访问请开启 HTTPS。
- App 和其他设备使用访问令牌。令牌首次启动时自动生成，请只分享给需要打印的设备。
- 修改设置、管理授权、重置令牌、退出程序等操作在桌面版只能在本机界面完成，不提供网络接口；服务器版只能在登录后的管理界面完成。
- 助手不会按任务里给出的地址去抓取远程内容。
- 助手只连接在本机界面里添加过的打印机，任务不能指定任意网络地址。蓝牙打印机只能在本机管理界面添加，任务不能指定蓝牙设备标识或 GATT 特征；BLE 发现只在用户点击时进行，不后台扫描。
- IPPS 打印机首次添加时记住证书指纹，之后证书变了就拒绝连接，需要在界面里重新确认。
- 蓝牙请求一律按无来源处理，必须带配对得到的令牌；请求通道要求加密链路。
- 经云端中转的任务内容端到端加密：配对时手机或后端直接扫描、复制助手屏幕上的一次性密钥，中转服务无法插入中间；之后每台设备有独立密钥，请求带时间戳并防重放。中转服务只能看到密文和助手 ID。手机打开的配对页面由中转服务提供，请只用自己信任的中转服务。Workers 部署见 [docs/relay.md](docs/relay.md#cloudflare-workers-部署)。
- 共享到局域网（AirPrint / Mopria）和虚拟网络打印机都要在界面里逐个打开，开启后同一局域网的设备无需配对即可往对应的打印机打印。虚拟网络打印机默认只接收本机的连接。
- 添加其他电脑上的打印机时，本机助手作为一台设备与对方配对；对方可以随时在“访问授权”里撤销。
- 日志和任务记录不保存打印内容。面单通常包含姓名、电话和地址。

发现安全问题请通过 GitHub 的 Security Advisory 私下报告，不要公开提 issue。

## 开发

需要：

- Rust：版本由 `rust-toolchain.toml` 固定，装好 [rustup](https://rustup.rs/) 后会自动安装。
- Node.js 22 或更高，pnpm（版本见 `package.json` 的 `packageManager`）。
- Linux 另需 `libwebkit2gtk-4.1-dev`、`libayatana-appindicator3-dev`、`librsvg2-dev`（Debian / Ubuntu 的包名）。

```bash
pnpm install
pnpm tauri dev                     # 启动界面开发服务器和桌面程序
```

构建：

| 目标 | 命令 | 输出 |
| --- | --- | --- |
| Windows 单个 exe | `pnpm tauri build --no-bundle` | `target/release/` |
| macOS 通用版 `.app` 和 DMG | `pnpm tauri build --target universal-apple-darwin --bundles app,dmg`（先 `rustup target add aarch64-apple-darwin x86_64-apple-darwin`） | `target/universal-apple-darwin/release/bundle/macos/`、`target/universal-apple-darwin/release/bundle/dmg/` |
| Linux AppImage | `pnpm tauri build --bundles appimage` | `target/release/bundle/appimage/` |
| 服务器 | `cargo build --release --bin oneosx-print-server`（先有 `ui/dist`） | `target/release/` |
| 云端中转 | `cargo build --release --bin oneosx-print-relay`（先有 `ui/dist`） | `target/release/` |
| 云端中转（Cloudflare Workers） | `pnpm --dir workers/relay deploy`（先 `pnpm --dir ui build`） | Cloudflare 账号 |

本地构建只用于开发；正式发布物由 CI 构建，推送 `v*` 标签时触发，流程和签名配置见 [docs/release.md](docs/release.md)。

架构约束、交付标准、检查命令和代码约定见 [AGENTS.md](AGENTS.md)。

## 贡献

欢迎提 issue 和 PR。提交前请阅读 [AGENTS.md](AGENTS.md)，其中的约束对人和 AI 助手同样适用。涉及真实打印机的改动，请在 PR 里写明测试用的型号、系统版本和连接方式。

## 许可证

本项目（打印助手、桌面版、服务器版、界面）以 [GNU General Public License v3.0 or later](LICENSE) 发布；JS SDK（`sdk/js`）单独以 [Apache License 2.0](sdk/js/LICENSE) 发布，方便业务系统引入。
