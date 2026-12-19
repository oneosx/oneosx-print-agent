# AGENTS.md

[English](AGENTS.md) | [简体中文](AGENTS.zh-CN.md)

给在本仓库工作的 AI 助手和贡献者的约定。产品介绍和路线图见 [README.md](README.zh-CN.md)。

## 当前状态

- M1–M7 的功能已实现（原始指令、标签、PDF、图片、HTML 打印，打印参数、能力查询、系统打印队列跟踪，RAW / IPP 网络打印机、mDNS 发现、蓝牙接入、BLE GATT 蓝牙打印机，全平台和服务器版，模板、设计器和校准，助手之间转发、云端中转（Rust 服务和 Cloudflare Workers 两种部署）、AirPrint / Mopria 共享、虚拟网络打印机）。剩下在真实 Windows、GP-1134T、A4 打印机、网络打印机、蓝牙设备和蓝牙打印机、iPhone / 安卓和两台电脑之间验收，以及第一次发布。CI 在 Windows、macOS、Linux 上运行。
- 已建的模块：`crates/agent` 里有 `agent`（门面 `Agent`）、`access`（来源授权、设备配对、Host 校验）、`queue`/`job`（任务、队列、打印队列跟踪）、`printers`/`net`（打印机注册表、RAW TCP）、`discovery`（mDNS）、`ipp`（IPP 客户端、IPPS 证书固定、PWG 位图）、`raster`（`hayro` 渲染 PDF、图片解码，按打印机分辨率出 1 位位图）、`encode`（文本编码，标签模板和位图到 TSPL、ZPL、ESC/POS、CPCL）、`bluetooth`（BLE 外设、分帧，经 `tunnel` 转进 HTTP 路由）、`bluetooth_printer`（BLE GATT 中心角色：发现、列出 GATT 特征、探测和分包写入）、`tunnel`（蓝牙和中转共用的请求分发：按通道限定可达接口和响应大小）、`relay`（云端中转客户端：WebSocket 连出、端到端加密、中转配对）、`peer`（其他电脑上的助手：配对、转发任务、跟踪对方任务）、`raw_port`（虚拟网络打印机：RAW 端口监听）、`share`（共享为 AirPrint / Mopria 打印机：IPP 服务端、URF 和 PWG 位图解码、mDNS 广播）、`system`（Windows 上是 winspool 和 Windows.Data.Pdf 渲染，macOS、Linux 上通过 IPP 直连本机 CUPS）、`render`（HTML 转 PDF 的接口、`sandbox_html`）、`admin`（桌面 IPC 命令和服务器管理接口共用的命令层）、`logging`（日志初始化和界面用的日志尾巴）、`http`、`server`、`config`、`events`。`crates/server` 是无界面服务器版（`oneosx-print-server`）：管理接口、登录、无头 Chromium 渲染 HTML、内嵌界面资源。`relay/` 是可自行部署的云端中转服务（`oneosx-print-relay`）：无状态转发密文信封、限流、内嵌手机页。`workers/relay/` 是协议相同的 Cloudflare Workers 版本（每个助手一个 Durable Object，WebSocket Hibernation，另有限流和心跳）。`src-tauri` 只做外壳：IPC 命令（`commands.rs`）、HTML 渲染实现（`render.rs`）、托盘、日志、开机启动、内嵌资源。
- 下面的目录结构是目标形态，表里的模块按里程碑逐个建，没建的模块不要先建空壳。代码和本文件有出入时以代码为准，并在同一个 PR 里更新本文件。
- 技术选型已确定：桌面外壳用 Tauri 2，界面用 React。要换选型，先改 README 和本文件，再动代码。
- 项目没有历史包袱。不需要兼容雏形的端口、接口路径或任何旧客户端。
- 只做当前里程碑（README 路线图里第一个没勾完的功能里程碑）。不要顺手实现后面里程碑的内容。
- 两项技术验证还没在真实环境做：各浏览器访问本机服务的行为、电脑作为蓝牙外设在真实手机上的连接和配对。结论出来前不要围绕它们做假设性的兼容代码。

## 项目是什么

混沌打印助手（oneosx Print Agent）是一个免安装的桌面打印助手。它接收浏览器、手机和其他系统推来的打印任务，静默打到本机能到达的打印机上。

刚性需求有三条，任何设计取舍都不能牺牲它们：

1. **浏览器静默推送打印任务**，覆盖标签、面单和传统文档（如 A4）。典型场景：管理后台 `oneosx.com/admin` 里点击“打印面单”，任务经 JS SDK 静默送到本机助手出纸。这里说的是任务从网页发起，不限定任务内容的格式。
2. **手机和其他设备可以通过网络或蓝牙连接助手，推送打印任务**。
3. **打印机不局限于本机**：除了系统里安装的打印机，用户可以在助手里配置网络打印机，本机不需要装驱动。

打印机的目标是覆盖常见型号，不追求全覆盖。M1 的验收设备是佳博 GP-1134T（TSPL，203 DPI，USB），也就是雏形用的那台。

主要用户是仓库和门店里不懂技术的操作员，以及对接它的业务系统开发者。

项目源自一个未开源的 Go 雏形（单文件 HTTP 服务 + 控制台窗口 + 托盘，只支持 TSPL 打到 Windows 系统打印机）。M1 要覆盖雏形的能力，但不沿用它的代码、接口形状和品牌名。雏形里必须避开的问题列在[不要重蹈的问题](#不要重蹈的问题)。

## 目标结构

```text
Cargo.toml        workspace
crates/agent/     核心库：任务、队列、渲染、指令编码、输出通道、HTTP 服务、配置、共用的管理命令
crates/server/    无界面服务器版：管理 HTTP 接口、登录、HTML 渲染（无头 Chromium）、内嵌界面
src-tauri/        桌面外壳：窗口、托盘、开机启动、单实例、IPC 命令、HTML 渲染
packaging/linux/  服务器版和中转服务的 systemd 服务文件
ui/               前端：桌面界面和手机端页面
sdk/js/           浏览器接入用的 JS SDK
relay/            云端中转服务（oneosx-print-relay），可自行部署
workers/relay/    Cloudflare Workers 版中转（Durable Objects，协议相同）
```

依赖方向只有一个：`src-tauri` 和 `crates/server` 依赖 `crates/agent`，反过来不行，两者之间也不互相依赖。`relay/` 和 `workers/relay/` 都不依赖任何 crate，只通过协议和助手交互（协议定义在 `crates/agent/src/relay/` 和 `relay/src/protocol.rs`，Workers 版在 `workers/relay/src/protocol.ts`，SDK 的实现在 `sdk/js/src/relay.ts`，改动必须同步）。`crates/agent` 不依赖任何 GUI 库，必须能脱离外壳单独测试。HTML 转 PDF 由 `crates/agent` 定义接口：桌面版用系统 WebView 实现（Windows 是 WebView2，macOS 是 WKWebView，Linux 是 WebKitGTK），服务器版用无头 Chromium 实现；两者都先经过 `render::sandbox_html`。

`crates/agent` 内部按职责分模块：

| 模块 | 职责 |
| --- | --- |
| `job` | 任务、内容类型、打印参数、状态机、最近记录 |
| `queue` | 每台打印机一条串行队列，超时、取消、幂等 |
| `printer` | 打印机注册表（系统打印机加用户配置的网络和蓝牙打印机）、档案（指令集、分辨率、纸张）、能力查询、状态 |
| `render` | HTML 转 PDF 的接口和 `sandbox_html`（实现在 `src-tauri/src/render.rs` 和 `crates/server`） |
| `raster` | PDF 和图片到打印机分辨率的位图（`hayro`），给 RAW 和 IPP 打印机用；系统打印机由 `system` 后端渲染 |
| `encode` | 标签模板和位图到 TSPL、ZPL、ESC/POS、CPCL 字节 |
| `transport` | 输出通道：系统打印队列（`system`：winspool 或 CUPS）、RAW TCP（`net`）、IPP（`ipp`）、BLE GATT（`bluetooth_printer`） |
| `discovery` | 局域网打印机发现（mDNS） |
| `http` | 网络接入：axum 路由、来源授权、令牌、跨域、事件推送 |
| `bluetooth` | 蓝牙接入：助手作为外设提供服务，分帧接收请求，经 `tunnel` 转进和 HTTP 相同的路由 |
| `relay` | 云端中转：助手连出到中转服务，解密请求后经 `tunnel` 转进和 HTTP 相同的路由 |
| `peer` | 其他电脑上的助手：配对、转发任务、跟踪对方任务 |
| `share` | 共享为 AirPrint / Mopria 打印机：IPP 服务端、mDNS 广播 |
| `raw_port` | 虚拟网络打印机：监听 RAW 端口，收到的字节作为原始指令任务 |
| `config` | 配置的读写和默认值 |

任务的处理路径由内容类型和打印机类型决定，只有下面这几种，不要新增旁路：

| 内容 | 目标打印机 | 路径 |
| --- | --- | --- |
| 原始指令 | 任意 | 直接进 `transport` |
| 文档（PDF、图片、HTML） | 有驱动的系统打印机 | HTML 经 `render` 转成 PDF，后端渲染并输出到驱动，随后跟踪系统打印队列到 `printed` |
| 文档、标签模板 | RAW TCP 或 BLE GATT 蓝牙打印机，或以原始方式使用的系统打印机 | `render` 出位图（模板跳过），`encode` 成指令，进 `transport` |
| 文档 | IPP 网络打印机 | 打印机支持该格式时直接进 `transport`，否则先 `render` 成它支持的格式 |
| 任意 | 其他电脑助手上的打印机 | 原请求原样转发给那台电脑的助手（`peer`，幂等键是本机任务 ID），由它渲染、编码和校准，本机只跟踪对方任务 |

## 硬性约束

改动违反下面任何一条，都需要先在 issue 里讨论。

### 免安装

- 发布物是单个可执行文件，界面资源全部内嵌。
- 不需要管理员权限。不写 `HKLM`，不装系统服务，不装驱动，不改系统证书库。
- Windows 下静态链接 CRT，不依赖 VC++ 运行库。
- 第三方原生库优先静态链接。只能用动态库时，把它内嵌进可执行文件，首次使用时释放到用户缓存目录，校验哈希后再加载。除此之外运行时不依赖任何外部文件。
- 缺少 WebView2 运行时时，用原生对话框说明原因并给出下载地址，不能无声退出。
- 配置和日志默认放在当前用户的配置目录。可执行文件同级存在 `data/` 目录时，改用该目录。
- 新增依赖前评估它对体积的影响，并确认许可证与 GPL-3.0-or-later 兼容（JS SDK 仍为 Apache-2.0，方便网页直接引入）。

### 打印正确性

原始指令：

- 字节原样送达，任何环节都不做转码或换行归一。
- 文本转字节必须显式指定编码。TSPL 内置中文字体按 GBK 取码，不能默认按 UTF-8 发送。
- 指令字符串里的引号和控制字符必须按该指令集的规则转义或剔除，不能把用户输入拼进指令。
- 模板坐标从毫米和 DPI 计算，不写死点数。

文档：

- 默认按实际大小输出。缩放只在任务明确要求时发生。
- 纸张、方向、份数、双面、色彩、纸盒由任务参数决定。打印机不支持某项参数时，任务失败并说明原因，不静默忽略。
- 渲染成位图时使用打印机的原生分辨率，不做二次重采样，否则条码可能扫不出来。
- 转成黑白位图时默认用阈值法。抖动只在任务明确要求时使用，它会破坏条码和小字。
- 任何路径都不弹打印对话框。

任务：

- 同一台打印机的任务严格串行，不同打印机互不阻塞。
- `submitted` 表示输出通道已接收，`printed` 表示已出纸。两者不能混用，界面和接口文案也要区分。拿不到出纸结果的通道（多数 RAW TCP 打印机）停在 `submitted`。
- 客户端超时或断开后，尚未送出的任务必须取消。不能出现“告诉客户端失败，随后又打印出来”的情况。
- 带相同幂等键的重复请求返回同一个任务，不重复出纸。
- 所有接入通道（HTTP、蓝牙、中转、共享打印、虚拟网络打印机）进入同一个任务模型、同一套授权和同一条队列，不能有绕过它们的旁路。
- 蓝牙接入的分块传输必须校验完整性。传输中断或校验失败的任务不进入队列。

打印机配置：

- 每台打印机有固定的 ID。接口和任务用 ID 指定打印机，不用名称或地址。
- 系统打印机每次实时读取，不写进配置。用户添加的网络和蓝牙打印机写进配置。
- 网络连接必须有连接超时和写超时。打印机不可达时当前任务失败并给出原因，不能让队列无限挂起。

### 安全

- 浏览器请求按 `Origin` 判断来源。新来源必须由用户在桌面界面上确认后才进入白名单，授权可以撤销。不使用 `Access-Control-Allow-Origin: *`。探活接口例外：它回显请求的 `Origin`，以便 SDK 在授权前找到助手。
- 需要授权的接口必须校验 `Host` 头，只接受回环地址和本机地址，防止 DNS 重绑定攻击。
- 共享打印（AirPrint / Mopria）是例外：`/ipp/print/<打印机 ID>` 不用令牌和来源授权，用户在桌面界面上把某台打印机设为共享就是授权，且只在局域网访问开启时对已共享的打印机应答，其余一律回 IPP `client-error-not-found`。它的 `Host` 头只接受 IP 字面量、`localhost` 和 `*.local`（mDNS 名称），其余回 403。任务以 `shared` 来源进入同一条队列。
- 蓝牙设备同样需要在桌面界面上确认后才能提交任务。
- 虚拟网络打印机（RAW 端口）只能由用户在管理界面添加，默认只监听 `127.0.0.1`；允许局域网的端口只在局域网访问开启时监听。收到的字节作为原始指令任务原样进入同一条队列，不能监听助手自己的 HTTP 端口。
- 经中转的任务内容端到端加密，密钥在配对时由助手和客户端直接约定（ECDH P-256、HKDF-SHA256、AES-256-GCM），之后每台设备一把密钥，请求带时间戳和防重放 ID。中转服务只转发密文，不保存任何状态。
- 非浏览器客户端使用访问令牌。令牌首次启动时随机生成，比较时用常数时间算法。
- 管理操作（改设置、管理授权、重置令牌、开机启动、退出）在桌面版只走 Tauri IPC，不提供 HTTP 接口。唯一的例外是服务器版的 `/admin/api`：必须登录（Argon2id 密码、HttpOnly + SameSite=Strict 会话 Cookie），每个请求带 `X-Oneosx-Admin` 头，失败次数限速，永远不经蓝牙暴露。
- 无需授权的接口只有探活（以及上面已共享打印机的 IPP 接口和它的图标 `/ipp/icon.png`），探活返回内容不包含主机名、网卡地址和打印机名。
- 助手不替任务抓取远程地址。HTML 内容由任务直接携带。
- 添加、修改、删除打印机是管理操作，只走 IPC（服务器版走登录后的管理接口）。任务不能携带目标地址，助手只连接配置里已有的打印机，否则网页可以借助手向局域网任意主机发数据。
- 渲染任务 HTML 的 WebView 与界面的 WebView 隔离，不拥有任何 IPC 权限。
- 请求体有大小上限，PDF 页数和位图尺寸有上限。
- 日志和任务记录不保存打印内容，也不打印令牌。任务内容在任务结束后即释放。

### 平台代码

- 平台相关代码只放在 `transport`、`render` 的平台实现和 `src-tauri` 里，用 `cfg` 隔离。
- `unsafe` 只允许出现在 FFI 封装里。workspace 默认 `deny(unsafe_code)`，FFI 模块在模块顶部显式放开，每一处 `unsafe` 都写 `// SAFETY:` 说明。句柄和设备上下文用 RAII 类型管理，保证出错路径也能释放。
- 阻塞的系统调用和渲染不能跑在异步运行时的工作线程上，放进 `spawn_blocking` 或专用线程。
- 整个 workspace 必须能在 Windows、macOS、Linux 上编译并通过测试；测试里系统打印机用 `testing.rs` 的替身，CUPS 和 IPP 用测试内的假服务器。

### 界面

- 所有面向用户的文字走 i18n，12 种语言都要齐全，缺一条就是类型错误。新增文字先加到 `zh-CN`，再补齐其他语言。
- 启动流程不能有阻塞式的询问。服务必须在进程启动后立即可用。
- 关闭窗口是最小化到托盘，退出只在托盘菜单里。
- 界面状态靠事件推送更新，不做“刷新”按钮。

## 交付标准

一项功能满足下面全部条件才算完成：

- 逻辑有自动化测试。涉及硬件的部分有手测记录，并更新兼容性列表。
- 每条失败路径都有稳定的错误码和中英文可读的错误信息。
- 接口变更同步更新接口描述文件和 JS SDK 的类型。
- 格式、静态检查和测试在 Windows、macOS、Linux 的 CI 上全部通过。
- 没有新增 clippy 警告，没有新增约定之外的 `unsafe`。
- 用户能感知的变化写进 README 和变更日志。

发布版本另外要求：

- 发布物只由 CI 构建，不接受本地构建的文件。
- 发布物附 SHA-256 校验和与构建来源证明。
- 正式版本的可执行文件必须经过代码签名。签名申请通过前只发预发布版本，并在发布说明里写明未签名。
- 依赖的许可证和安全公告检查通过。
- 版本号遵循语义化版本。`/api/v1` 定稿后不做破坏性变更，需要时新开 `/api/v2`。
- 版本发布后，把仓库根目录 `latest.json` 的 `version` 和 `url` 改成新版本并推到 `main`。已安装的助手每天读一次这个文件，发现新版本只在「关于」里提示，不自动下载。

## 不要重蹈的问题

雏形里已经确认的缺陷，新实现必须避开：

- 启动时在控制台询问是否开机启动，并等待 15 秒，这期间服务不可用。
- 请求超时后任务仍留在队列里，稍后照常打印，客户端重试就会出两张。
- 所有打印机共用一条队列。
- 中文按 UTF-8 发给只认 GBK 的字体。
- 标签文字用 Go 的 `%q` 加引号，转义规则和 TSPL 不一致。
- 坐标按 203 DPI 写死，尺寸参数只影响 `SIZE` 指令。
- 省略 `gapMm` 时得到 0 而不是默认值。
- 默认无鉴权，跨域全放开，探活接口返回主机名和全部网卡地址。
- 只读 `PRINTER_INFO_2.Status` 判断在线，漏掉了“脱机使用打印机”属性位。
- HTTP 服务占用 9100 端口，这是 RAW 打印的惯用端口。
- 端口和令牌只能通过环境变量设置，双击运行的用户改不了。

## 命令

CI（`.github/workflows/ci.yml`）跑的就是下面这些：

```bash
pnpm install
pnpm --dir ui build              # 编译 src-tauri 前必须先有 ui/dist
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check                 # 许可证、安全公告、依赖来源，配置在 deny.toml
pnpm --dir ui typecheck
pnpm --dir ui lint
pnpm --dir sdk/js typecheck
pnpm --dir sdk/js test
pnpm --dir sdk/js build
pnpm --dir workers/relay typecheck
pnpm --dir workers/relay test       # 启动本地 wrangler dev，依赖 ui/dist
pnpm --dir workers/relay build
```

运行和构建：

```bash
pnpm tauri dev                   # 开发模式，界面热更新
pnpm tauri build --no-bundle     # Windows 单文件 exe
pnpm tauri build --target universal-apple-darwin --bundles app,dmg  # macOS 通用版 .app 和 DMG
pnpm tauri build --bundles appimage                               # Linux AppImage
cargo build --release --bin oneosx-print-server                   # 服务器版（先 pnpm --dir ui build）
cargo build --release --bin oneosx-print-relay                    # 云端中转服务（先 pnpm --dir ui build）
pnpm --dir workers/relay dev                                      # Workers 中转本地开发
pnpm --dir workers/relay deploy                                   # 部署到 Cloudflare Workers（先 pnpm --dir ui build）
ONEOSX_TEST_HTML_RENDER=1 cargo test -p oneosx-print-agent-desktop --test html_render   # 真实 HTML 渲染，Linux 上套 xvfb-run -a
```

Linux 发布构建固定在 Ubuntu 22.04，保证 glibc 兼容范围。

提交前跑与改动相关的检查。只改 Rust 就不必跑前端检查，反之亦然。

`cfg(windows)` 的代码在 macOS 和 Linux 上不会被编译。改了这部分代码，在 macOS 或 Linux 上用 `scripts/check-windows.sh`（参数传给 `cargo clippy`，如 `-p oneosx-print-agent`）做 Windows 目标的类型检查。它需要 `rustup target add x86_64-pc-windows-msvc` 和 clang，只检查不链接；以 CI 的 Windows 任务为准。
发布配置是 `panic = "unwind"`：第三方解析库（如 `hayro`）的 panic 由 `raster` 捕获，变成任务失败，不能让整个助手退出。不要改回 `abort`。

发布：版本号在根 `Cargo.toml` 的 `workspace.package.version`，推送同名的 `v*` 标签触发 `.github/workflows/release.yml`；手动运行它（`workflow_dispatch`）只构建不发布，用于预演。签名证书放在 `release` 环境的 secrets 里，步骤见 `docs/release.md`。Windows 和 macOS 都签好名之前，发布一律标为预发布。

## 代码约定

- Rust 用 rustfmt 默认风格，clippy 零警告。工具链版本由 `rust-toolchain.toml` 固定。
- 库代码的错误用 `thiserror` 定义类型。除测试和启动初始化外，不用 `unwrap` 和 `expect`。
- 日志用 `tracing`，带上任务 ID 和打印机名这类结构化字段。
- 标识符、代码注释和提交信息用英文。每个 Markdown 文档都有英文 `.md`（GitHub 默认显示）和简体中文 `.zh-CN.md` 两份；顶部保留语言切换链接，改动时同步更新两份。
- 英文品牌名一律小写 `oneosx`，产品英文名 `oneosx Print Agent`。中文品牌名是“混沌”，产品中文名“混沌打印助手”，中文界面和中文文档用中文名。代码标识符、包名和服务名（`oneosx-print-agent`）不变。
- 前端和 SDK 开启 TypeScript 严格模式。界面和 Rust 之间的类型集中在 `ui/src/api.ts`，每个类型注明对应的 Rust 定义；它也是唯一的传输切换点：在 Tauri 里走 IPC，在浏览器里走服务器版的 `/admin/api`。服务器版的管理页语言存在浏览器里。
- `ui` 构建里 `index.html` 用相对资源路径（同时服务 Tauri 和 `/admin/`），`mobile.html` 用绝对路径（`/m`）。
- 界面文字：每种语言一个目录 `ui/src/i18n/locales/<tag>/`，桌面在 `desktop.ts`，手机页在 `mobile.ts`，错误码翻译在 `errors.ts`。`zh-CN` 是源，它的键就是键集；其他语言用 `satisfies` 对应的 `*Messages` 类型，缺键或多键都是类型错误，所以加键要同时加进全部语言。`ui/src/i18n/index.ts` 是唯一决定语言的地方（跟随系统或手动选择；桌面存在配置的 `language` 里，手机页存在 `localStorage`），日期和数字格式都用它的 `lang`。原生文字（托盘、对话框、窗口标题）在 `src-tauri/src/i18n.rs`，同样覆盖全部语言。新增错误码必须同时加进 `crates/agent/src/error.rs`、`sdk/js/src/errors.ts` 和每种语言的 `locales/<tag>/errors.ts`。
- 主题：`ui/src/theme.ts` 是唯一决定深浅色的地方（跟随系统或手动选择），样式用 class 方式的 `dark` 变体。浅色和深色都要逐页检查。
- 只在 Rust 和 SDK 两边都出现的常量（服务名、端口范围），两边互相注明出处，改一边必须同时改另一边。
- JS SDK 不带运行时依赖，不依赖任何前端框架。
- 不要为了将来的需求预留抽象。新 trait 要么隔离平台或设备差异，要么已经有第二个实现。

## 测试

- 纯逻辑（指令生成、队列、状态机、授权）写单元测试，在任何系统上都要能跑。
- 指令编码用字节级的期望值断言，覆盖中文、引号、空行和超长文本。
- 渲染用基准图比对，覆盖标签纸和 A4，覆盖条码。
- 自动化测试只用测试替身和测试内的假服务器（IPP、CUPS、蓝牙对端），不向真实打印机发任务。真实 HTML 渲染测试是 `src-tauri/tests/html_render.rs`，需显式开启（WebKit 必须跑在主线程，所以不用默认测试框架）。
- 涉及真实设备的改动需要手测，并在 PR 里写明打印机型号、系统版本、连接方式和结果。原始指令和标签模板的改动至少在验收设备上测过。
- 浏览器接入的改动需要在受支持的浏览器上逐个验证，并在 PR 里写明浏览器和版本。

## 提交和 PR

- 提交信息用 [Conventional Commits](https://www.conventionalcommits.org/)，例如 `feat(queue): cancel job on client disconnect`。
- 一个 PR 只做一件事。
- 不提交构建产物、可执行文件、证书和 `.env`。
