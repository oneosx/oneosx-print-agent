# JS SDK

[English](sdk.md) | [简体中文](sdk.zh-CN.md)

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

`agent.endpoint` 是正在用的助手地址，`agent.version` 是它的版本。有备用助手时见[多助手切换](#多助手切换)。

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
| `template` | `template`，`data?` | 打印模板，见[模板打印](#模板打印) |

## 文档参数

`options` 只用于 `pdf`、`image`、`html`、`template`，打印机不支持的参数报 `unsupported_option`，不会被静默忽略。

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
| `header` / `footer` | 只用于 `html`：每页顶部、底部的 HTML 片段，各不超过 64 KiB |
| `marginsMm` | 只用于 `html`：`{ top, right, bottom, left }`，每项 0–100 mm |

RAW 网络打印机打印文档需要在打印机档案里设置纸张尺寸（`profile.media`），否则报 `media_required`。这类打印机的纸张 ID 是 `media`。

### 页眉页脚

HTML 文档可以带页眉页脚，页码由助手填入：

```js
await agent.print({
  content: { type: "html", html: reportHtml },
  options: {
    paper: "a4",
    header: `<div style="font-size:9pt;text-align:right">出库单 ${order.no}</div>`,
    footer: `<div style="font-size:9pt;text-align:center">第 {{page}} 页，共 {{pages}} 页</div>`,
  },
});
```

- 正文排在页边距以内，页眉在上边距里垂直居中，页脚在下边距里垂直居中，左右与正文对齐。
- 页边距默认是 0；带页眉时上边距默认 15 mm，带页脚时下边距默认 15 mm。用 `marginsMm` 改，扣掉页边距后正文的宽和高都至少要留 10 mm。
- `{{page}}` 换成当前页码，`{{pages}}` 换成总页数。
- 页眉页脚只用于 `html`，用在其他内容上报 `bad_request`。

## 模板打印

模板是一份 JSON：纸张大小加上一组摆放好的文字、条码、线条、矩形、图片和表格，`{{字段}}` 处填入数据。模板可以在桌面版的「模板」里画好导出，也可以在网页里请操作员现场设计（见[设计器](#设计器)）。字段说明和示例见 [templates.md](templates.zh-CN.md)。

```js
const job = await agent.print({
  printer: labelPrinter.id,
  content: {
    type: "template",
    template,                                    // 模板 JSON
    data: orders.map((o) => ({ no: o.no, receiver: o.receiver })), // 数组：每条数据一页
  },
});
```

- `data` 是对象时打一页，是对象数组时每条数据一页，按顺序，最多 1000 条，超过报 `too_many_pages`，空数组报 `empty_content`。不传时打一页空数据。
- `copies` 把整组页面重复打印（逐份）。
- 不指定 `paper` / `paperSize` 时按模板的页面尺寸出纸；连续纸模板用打印机设置的连续纸。
- 打印机要能打文档（`capabilities.documents`）。模板写错报 `invalid_template`，条码内容不合规则报 `invalid_barcode`，错误信息里有元素 ID 和字段名。

## 预览

`agent.preview(request, { maxPages, signal })` 按真实打印的流程排版，但不进队列、不出纸。参数检查和 `print()` 一样，`pdf`、`image`、`html`、`template` 以外的内容报 `preview_unavailable`。

```js
const preview = await agent.preview(
  { printer: labelPrinter.id, content: { type: "template", template, data } },
  { maxPages: 3 },
);
for (const page of preview.pages) {
  const img = new Image();
  img.src = `data:image/png;base64,${page.png}`;
  img.style.width = `${page.widthMm}mm`;        // 按实际尺寸显示
  container.append(img);
}
console.log(`共 ${preview.totalPages} 页`);     // 每份的页数，可能多于 pages.length
```

- `maxPages` 是 1–50，默认 10。
- `exact` 为 `true`（标签机、小票机）时，图片就是打印机收到的黑白点阵，分辨率是打印机的 DPI。其他打印机是 150 DPI 的近似图，实际效果以驱动为准。
- 预览不含打印机的校准调整（见 [templates.md](templates.zh-CN.md#校准)）。
- `idempotencyKey` 不会随预览发送。

## 查看输出

任务打完后，助手为最近的任务留了第 1 页的缩略图和实际发给打印机的内容，排查“印出来不对”时有用。

```js
const job = await agent.job(id);
if (job.record.thumbnail) {
  const png = await agent.jobThumbnail(id);     // Blob，PNG，长边 320 px
  img.src = URL.createObjectURL(png);
}
if (job.record.output) {
  const blob = await agent.jobOutput(id);       // Blob：PDF、图片或打印指令
  const ext = { pdf: "pdf", image: blob.type === "image/jpeg" ? "jpg" : "png", commands: "prn" }[job.record.output.kind];
  download(blob, `${id}.${ext}`);
}
```

- 缩略图只对 `pdf`、`image`、`html`、`template` 任务生成。
- 输出是发给打印机的原样字节：标签机、小票机是打印指令，系统打印机和 IPP 打印机是 PDF（或原图）。只保留最近 20 个任务，单个超过 32 MiB 的不保留。
- 没有保留时报 `output_unavailable`。助手重启后都会清空。

## 设计器

网页可以请操作员在桌面版里设计或修改模板，类似 Lodop 的设计模式。助手把窗口切到「模板」页，操作员点「保存并返回」后，模板交回网页：

```js
const controller = new AbortController();
try {
  const template = await agent.design({
    template: savedTemplate,       // 可省略：从空白模板开始
    data: sampleOrder,             // 示例数据，画布和预览用它填充
    title: "快递面单",             // 显示给操作员
    signal: controller.signal,     // controller.abort() 关闭设计器，不保存
  });
  await saveTemplate(template);
} catch (error) {
  if (error.code === "design_canceled") return; // 操作员取消
  throw error;
}
```

- 调用会一直等到操作员保存或取消，最长 2 小时，超时报 `wait_timeout`。网页关闭或调用 `abort()` 时设计器自动结束。
- 同一时间只能有一个网页在设计，另一个网页正在设计时报 `design_busy`。
- 只有桌面版有设计器，服务器版报 `design_unavailable`。
- 只能由操作员授权过的网页发起；用设备令牌或蓝牙连接时不可用。
- 交回的模板已经过助手检查，可以直接用来打印。

## 多助手切换

一台电脑上的助手不可用时，网页可以改用另一台（例如仓库里常开的打印服务器）。`endpoints` 按优先顺序列出地址：

```js
const agent = await connect({
  endpoints: ["http://127.0.0.1:19100", "http://192.168.1.20:19100"],
  timeoutMs: 1500, // 每个地址的探活时间
});
console.log(agent.endpoint); // 选中的地址
```

- 所有地址同时探活，排在前面的能用就用它；后面的地址只在前面的都没有应答时才会选中。挂掉的地址最多耽误 `timeoutMs`。
- 每个助手分别授权这个网站：第一次切到某个助手时，那台电脑上会弹出确认。设备令牌只对发出它的助手有效。
- 只在 `connect()` 和 `agent.reconnect()` 时选择助手。连接后请求失败不会自动换一个助手，**任务也绝不会自动重发到另一个助手**：前一个助手可能已经收到任务，再发一次会打出两份。
- `agent.reconnect()` 按同样的顺序重新选择，优先的助手恢复后也会切回去。正在进行的 `subscribe()` 随之切换；已有的 `job` 仍然查询原来那个助手。切换后打印机 ID 可能不同，要重新调用 `agent.printers()`。

`print()` 报 `network_error` 时，任务可能已经到了助手，也可能没到。可以这样处理：

```js
try {
  await agent.print(request); // request 带 idempotencyKey
} catch (error) {
  if (error.code !== "network_error") throw error;
  const before = agent.endpoint;
  await agent.reconnect();
  if (agent.endpoint === before) {
    await agent.print(request); // 同一个助手：相同的 idempotencyKey 不会重复出纸
  } else {
    // 换了助手：先确认原来那台没有打印，再由操作员决定是否重打
  }
}
```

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
- 蓝牙可以提交模板任务，但不能预览、查看缩略图和输出，也不能打开设计器，这些调用报 `not_found`。`agent.reconnect()` 重新连上同一台设备。
- 蓝牙不推送事件：`subscribe()` 和 `job.done()` 每 2 秒轮询一次。
- 蓝牙传输慢，适合标签、面单和小图片。单个请求最大 2 MiB（Base64 之后），超过报 `payload_too_large`。
- 每次 GATT 写入默认 180 字节；连接只协商了最小 MTU 的老设备用 `frameSize: 20`。
- 连接断开时进行中的请求报 `network_error`，下一次调用自动重连。提交任务时带上 `idempotencyKey`，重试不会重复出纸。
- 协议（GATT 服务、分帧、校验）见 [bluetooth.md](bluetooth.zh-CN.md)，App 可以按它直接实现。UUID 由 SDK 导出（`BLUETOOTH_SERVICE_UUID` 等）。

## 云端中转

手机或业务后台和助手不在同一个网络时，可以经云端中转连接助手。助手在“设置 › 云端中转”里连上中转服务后，“配对设备”里的“云端中转”页给出配对链接 `https://<中转>/m/#relay=<助手>&code=<配对码>&key=<公钥>`（10 分钟内有效，只能用一次）。

```js
import { connect, pairRelay, parseRelayLink } from "@oneosx/print-agent";

parseRelayLink(link); // { relay, agent, code, key }，链接不对时报 bad_request
const credentials = await pairRelay(link, "门店后台");
saveSecret(JSON.stringify(credentials)); // { relay, agent, device, token, key }

const agent = await connect({ relay: credentials });
console.log(agent.endpoint); // "relay:<助手 ID>"
const job = await agent.print({ content: { type: "label", label }, idempotencyKey: order.id });
await job.done();
```

- 内容端到端加密：配对时手机（或后台）和助手用 ECDH 直接约定密钥，之后每个请求都用设备密钥加密（AES-256-GCM）。中转服务只转发密文，看不到令牌、打印内容和打印机。凭据里有设备令牌和密钥，要像密码一样保存。
- 只用 WebCrypto（`crypto.subtle`），浏览器页面必须是 HTTPS；Node 20 及以上可以直接用。
- `relay` 不能和 `baseUrl`、`endpoints`、`token` 同时传。
- 中转不推送事件：`subscribe()` 和 `job.done()` 每 2 秒轮询一次。可以预览，但不能查看缩略图和输出，也不能打开设计器，这些调用报 `not_found`。
- 助手没连着中转时报 `relay_offline`，助手没有及时应答时报 `relay_timeout`，`subscribe()` 和 `job.done()` 会继续重试。设备授权被撤销时报 `unauthorized`，需要重新配对。设备时间与助手相差超过 5 分钟时报 `request_expired`。
- `print()` 报 `relay_timeout` 时任务可能已经到了助手，重试时带相同的 `idempotencyKey`。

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
| `relay_offline` / `relay_timeout` | 助手没连着云端中转，或没有及时应答 |
| `request_expired` | 经中转的请求过期：设备时间与助手相差超过 5 分钟 |
| `wait_timeout` | `job.done()` 超时，任务已取消；`design()` 超过 2 小时 |
| `invalid_template` | 模板不合规则，信息里有元素 ID 和字段 |
| `invalid_barcode` | 条码内容不符合码制要求 |
| `too_many_pages` | 模板数据超过 1000 条，或文档页数超过上限 |
| `preview_unavailable` | 这类内容不能预览 |
| `output_unavailable` | 这个任务没有保留缩略图或输出 |
| `design_canceled` | 操作员取消了设计 |
| `design_busy` | 另一个网页正在设计 |
| `design_unavailable` | 这个助手不能设计模板（服务器版） |
| `origin_not_authorized` | 网站没有授权，或用设备令牌调用了 `design()` |
