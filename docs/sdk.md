# JS SDK

`@oneosx/print-agent`（源码在 `sdk/js`）是浏览器接入混沌打印助手的 SDK，没有运行时依赖。类型定义见 `sdk/js/src/types.ts`，每个类型注明了对应的 Rust 定义。

## 连接

```js
import { connect, pair } from "@oneosx/print-agent";

// 本机网页：探测 19100–19109 端口；网站首次连接时等待操作员在桌面上确认
const agent = await connect();

// 已配对的设备（局域网）：用配对得到的令牌
const { token } = await pair("http://192.168.1.20:19100", code, "仓库 1 号手机");
const lanAgent = await connect({ baseUrl: "http://192.168.1.20:19100", token });
```

令牌等同密码，保存在设备上，不要写进网页源码。

## 打印

```js
const printers = await agent.printers();          // 打印机列表
const caps = await agent.capabilities(printers[0].id); // 文档能力：纸张、纸盒、双面、色彩
const job = await agent.print({
  printer: printers[0].id,       // 省略时用默认打印机
  copies: 1,                     // 1..=100
  idempotencyKey: order.id,      // 重复提交返回同一个任务，不重复出纸
  content: { type: "pdf", data: pdfBytes },
  options: { scale: "fit" },
});
const record = await job.done(); // printed，或 submitted 且不再跟踪；失败抛 PrintAgentError
```

`agent.jobs()` 列出本客户端的任务，`agent.job(id)` 取回一个任务，`job.cancel()` 取消还在排队的任务。`agent.subscribe({ job, printers, error })` 实时接收任务和打印机变化。

## 内容类型

| `type` | 字段 | 说明 |
| --- | --- | --- |
| `raw` | `data`：字节或 Base64 | 原样发给打印机 |
| `text` | `text`，`encoding?` | 按编码转成字节，默认用打印机档案的编码（如 `gbk`） |
| `label` | `label` | 标签模板，助手按打印机的指令集和分辨率排版 |
| `pdf` | `data`：字节、Blob 或 Base64 | |
| `image` | `data` | PNG、JPEG，按 EXIF 方向摆正 |
| `html` | `html` | 自包含的 HTML，助手不会抓取外部资源 |

## 文档参数

`options` 只用于 `pdf`、`image`、`html`，打印机不支持的参数报 `unsupported_option`，不会被静默忽略。

| 参数 | 取值 |
| --- | --- |
| `paper` / `paperSize` | 能力里的纸张 ID，或 `{ widthMm, heightMm }`（二选一） |
| `orientation` | `portrait`、`landscape`；省略时跟随页面 |
| `scale` | `actual`（默认，实际大小）、`fit`、`fill` |
| `pages` | 页码范围，如 `1-3,5` |
| `duplex` | `simplex`、`long_edge`、`short_edge` |
| `color` | `color`、`monochrome` |
| `tray` | 能力里的纸盒 ID |
| `halftone` | `threshold`（默认，适合文字和条码）、`dither`（适合照片）；只对 RAW 网络标签机和票据机有效 |

RAW 网络打印机打印文档需要在打印机档案里设置纸张尺寸（`profile.media`），否则报 `media_required`。这类打印机的纸张 ID 是 `media`。

## 蓝牙

没有网络时，手机上的 Chrome 或 Edge（Android）和桌面 Chrome、Edge 可以通过 Web Bluetooth 连接助手。iOS 的浏览器不支持 Web Bluetooth。页面必须是 HTTPS（或 `localhost`），选择设备需要用户点击触发。

```js
import { connectBluetooth, pairBluetooth } from "@oneosx/print-agent";

// 桌面“配对设备”二维码里是 oneosx-print://pair?code=<code>&bt=<name>
const paired = await pairBluetooth(code, "仓库 1 号手机"); // 弹出设备选择
saveToken(paired.token);

const agent = await connectBluetooth({ device: paired.bluetoothDevice, token: paired.token });
const job = await agent.print({ content: { type: "label", label } });
await job.done();
agent.disconnect();
```

- 页面重新加载后，`connectBluetooth({ token, requestDevice: false })` 复用已授权的设备，不再弹选择框（需要浏览器支持 `getDevices()`），否则会再弹一次选择框。
- 蓝牙不推送事件：`subscribe()` 和 `job.done()` 每 2 秒轮询一次。
- 蓝牙传输慢，适合标签、面单和小图片。单个请求最大 2 MiB（Base64 之后），超过报 `payload_too_large`。
- 每次 GATT 写入默认 180 字节；连接只协商了最小 MTU 的老设备用 `frameSize: 20`。
- 连接断开时进行中的请求报 `network_error`，下一次调用自动重连。提交任务时带上 `idempotencyKey`，重试不会重复出纸。
- 协议（GATT 服务、分帧、校验）见 [bluetooth.md](bluetooth.md)，App 可以按它直接实现。UUID 由 SDK 导出（`BLUETOOTH_SERVICE_UUID` 等）。

## 错误码

所有调用失败都抛 `PrintAgentError`，`code` 是稳定的错误码，`status` 是 HTTP 状态（有的话）。完整列表见 `sdk/js/src/errors.ts` 的 `ERROR_CODES`，界面上的中英文说明见 `ui/src/i18n/errors.ts`。较新的助手可能返回 SDK 还不认识的错误码，按原样传出。

| 错误码 | 含义 |
| --- | --- |
| `agent_not_found` | 找不到助手（SDK 专有），蓝牙下也表示没有选择设备 |
| `network_error` | 连不上助手或连接中断（SDK 专有） |
| `unauthorized` | 令牌无效或已撤销，需要重新配对 |
| `origin_denied` / `authorization_timeout` | 操作员拒绝了网站，或没有及时确认 |
| `pairing_code_invalid` | 配对码错误、过期或已用过 |
| `printer_not_found` / `printer_offline` | 打印机不存在或离线 |
| `media_required` | RAW 网络打印机没有设置纸张尺寸，不能打印文档 |
| `unsupported_option` | 打印机不支持某项参数 |
| `ipp_rejected` | IPP 打印机拒绝了任务 |
| `tls_pin_mismatch` | IPPS 打印机的证书与添加时不同 |
| `bluetooth_unavailable` | 浏览器不支持 Web Bluetooth、蓝牙已关闭，或助手端蓝牙不可用 |
| `invalid_frame` | 蓝牙消息损坏或不完整，可以重试 |
| `wait_timeout` | `job.done()` 超时，任务已取消 |
