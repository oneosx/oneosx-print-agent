# 蓝牙接入协议

手机 App、小程序和其他设备可以不经网络，通过蓝牙低功耗（BLE）把打印任务推给混沌打印助手。助手作为 BLE 外设（GATT 服务端）广播服务，客户端连接后发送和 HTTP 接口相同的请求，经过同一套授权、校验和任务队列。浏览器里用 Web Bluetooth 的话，直接用 JS SDK 的 `connectBluetooth()`（见 [sdk.md](sdk.md)），不必自己实现本协议。

蓝牙吞吐量低（通常每秒几 KB 到几十 KB），适合标签、面单这类小任务。大文档请走局域网。

## 前提

- 在助手的设置里开启蓝牙。状态显示正在广播后，客户端才能发现它。
- 电脑的蓝牙适配器要支持外设模式（BLE peripheral）。Windows 需要 Windows 10 或更新版本；Linux 暂不支持。
- macOS 首次开启时系统会询问是否允许助手使用蓝牙，需要允许。
- 广播名称：macOS 上是助手设置里显示的名称（`oneosx-` 加 4 位十六进制）。广播包空间有限，系统可能截短名称；Windows 不能自定义广播名称，客户端看到的是电脑的蓝牙名称（即计算机名）。**客户端应按服务 UUID 过滤设备，不要按名称匹配。**

## GATT 服务

| 名称 | UUID | 属性 | 说明 |
| --- | --- | --- | --- |
| 服务 | `6f6e656f-7378-4000-8000-7072696e7400` | 主服务 | 广播包中包含此 UUID |
| 请求 | `6f6e656f-7378-4001-8000-7072696e7400` | Write、Write Without Response，要求加密 | 客户端 → 助手 |
| 响应 | `6f6e656f-7378-4002-8000-7072696e7400` | Notify | 助手 → 客户端 |
| 信息 | `6f6e656f-7378-4003-8000-7072696e7400` | Read，不要求加密 | `{"name":"oneosx-print-agent","version":"…","api":"v1"}`，与 `GET /api/v1/health` 相同 |

请求特征要求链路加密：第一次写入时，系统按双方设备的能力发起蓝牙配对。响应只会跟在请求之后发出，所以也走加密链路。

连接后的顺序：

1. 发现服务和三个特征。
2. 订阅响应特征的通知（写 CCCD）。**未订阅时写入请求特征会被拒绝**（带响应的写入返回 ATT 错误 `0x03` Write Not Permitted，不带响应的写入被丢弃），因为助手无法回复。
3. 把请求消息分帧写入请求特征，从响应特征的通知里重组响应消息。

## 分帧

一条消息（请求或响应）拆成若干帧，每次 GATT 写入或通知正好携带一帧：

| 偏移 | 长度 | 内容 |
| --- | --- | --- |
| 0 | 1 | 标志：bit 0 = FIRST（消息的第一帧），bit 1 = LAST（最后一帧），其余位必须为 0 |
| 1 | 2 | 消息 ID，u16 小端 |
| 3 | 4 | 仅 FIRST 帧：消息总长度（字节），u32 小端 |
| 7 | 4 | 仅 FIRST 帧：整条消息的 CRC-32（IEEE 802.3，与 zlib `crc32` 相同），u32 小端 |
| 3 或 11 | 其余 | 消息数据的下一段 |

- 只有一帧的消息同时置 FIRST 和 LAST。空消息也有一帧。
- 帧长度不超过 ATT MTU − 3（默认 MTU 23 时为 20 字节）。客户端应先协商更大的 MTU（Android `requestMtu(517)`）。不支持 ATT 长写（Prepare Write），偏移不为 0 的写入返回 `0x07` Invalid Offset。
- 助手按每个客户端各自的 MTU 拆分响应，帧长不小于 20 字节。同一条响应的帧连续发出，不与其他响应交错；但客户端仍应按消息 ID 重组。
- 校验：LAST 帧到达时，收到的长度必须等于声明的总长度，CRC-32 必须一致。
- CRC-32 校验值：`crc32("123456789") = 0xCBF43926`。

示例：消息 ID 为 `0x0102`、内容为 `{}`（2 字节，CRC-32 为 `0xA3A6BF43`）的单帧消息：

```text
03 02 01 02 00 00 00 43 BF A6 A3 7B 7D
```

### 限制和错误

| 情况 | 处理 |
| --- | --- |
| 请求消息超过 2 MiB | 回复 `invalid_frame` |
| 某条消息超过 30 秒没有收到新帧 | 丢弃，回复 `invalid_frame` |
| 没有 FIRST 帧就收到后续帧、帧数据超出声明长度、长度不符、CRC 不符、保留标志位非 0、FIRST 帧短于 11 字节 | 回复 `invalid_frame` |
| 同一 ID 的消息尚未处理完（接收中或等待响应）又收到它的 FIRST 帧 | 回复 `invalid_frame` |
| 同一连接同时在途的消息超过 4 条（接收中的加等待响应的） | 回复 `invalid_frame` |
| 帧短于 3 字节（读不出消息 ID） | 丢弃，不回复 |

出错的消息只回复一次 `invalid_frame`，它剩下的帧被静默丢弃，直到它的 LAST 帧或同 ID 的新 FIRST 帧。消息 ID 由客户端分配，在一条连接内不得与在途消息重复；收到响应后可以复用。响应超过 1 MiB 时改为回复 `payload_too_large`（413）。

## 请求和响应

消息内容是 UTF-8 JSON。

请求：

```json
{
  "method": "POST",
  "path": "/api/v1/jobs",
  "token": "<配对得到的令牌，可选>",
  "body": { "printer": "…", "content": { "type": "text", "text": "Hello" } }
}
```

- `method`：`GET`、`POST` 或 `DELETE`（大写）。
- `path`：接口路径，与 HTTP 接口相同。
- `token`：访问令牌，相当于 HTTP 的 `Authorization: Bearer <token>`。
- `body`：请求体 JSON，相当于 HTTP 的请求体。
- 不认识的字段会导致 `bad_request`。

响应：

```json
{ "status": 201, "body": { "id": "…", "state": "queued" } }
```

`status` 是 HTTP 状态码，`body` 是对应 HTTP 接口返回的 JSON（错误时为 `{"error":{"code","message"}}`，错误码与 HTTP 接口相同）；接口返回的不是 JSON 时 `body` 为 `null`。

可用的接口：

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/api/v1/health` | 探活，无需令牌 |
| `POST` | `/api/v1/pair` | 用配对码换令牌：`{"code":"…","deviceName":"…"}` → `{"token","device"}`，无需令牌 |
| `GET` | `/api/v1/printers` | 打印机列表 |
| `GET` | `/api/v1/printers/{id}/capabilities` | 打印机能力 |
| `POST` | `/api/v1/jobs` | 提交任务 |
| `GET` | `/api/v1/jobs` | 本设备的任务 |
| `GET` | `/api/v1/jobs/{id}` | 一个任务 |
| `DELETE` | `/api/v1/jobs/{id}` | 取消排队中的任务 |

其他路径和方法一律返回 `404 not_found`；事件推送（`/api/v1/events`）不经过蓝牙，需要时轮询 `GET /api/v1/jobs/{id}`（建议间隔 2 秒）。`POST /api/v1/jobs` 不支持 `"wait": true`（会占住连接），返回 `400 bad_request`。

## 授权

蓝牙设备和局域网设备一样要先配对：

1. 操作员在助手的“访问 → 配对设备”里生成配对码。只开蓝牙时，二维码内容是 `oneosx-print://pair?code=<配对码>&bt=<蓝牙名称>`。
2. 客户端通过蓝牙发送 `POST /api/v1/pair`，拿到令牌并保存。
3. 之后每个请求带上 `token`。令牌等同密码，可以在助手里撤销。

浏览器来源授权（`Origin`）不适用于蓝牙：蓝牙请求一律按无来源处理，必须带令牌。

## 断开

客户端取消订阅或断开连接后，助手丢弃这条连接上未完成的消息，正在处理的请求也随之取消，与 HTTP 连接断开的处理相同。已经进入队列的任务照常打印；用 `idempotencyKey` 重试不会重复出纸。
