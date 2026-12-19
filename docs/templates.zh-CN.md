# 打印模板

[English](templates.md) | [简体中文](templates.zh-CN.md)

模板是一份 JSON：一张纸的尺寸，加上摆在纸上的文字、条码、线条、矩形、图片和表格。业务系统只要传入数据，助手就把 `{{字段}}` 换成数据并打印，标签机、小票机和 A4 打印机都用同一份模板。

模板可以在桌面版的「模板」里拖拽设计，再导出 JSON 或复制调用代码；也可以由网页请操作员现场设计（[`agent.design()`](sdk.zh-CN.md#设计器)）。本文是模板 JSON 的完整说明，类型定义见 `sdk/js/src/types.ts` 的 `PrintTemplate`。

```js
import { connect } from "@oneosx/print-agent";

const agent = await connect();
const job = await agent.print({
  printer: printerId,
  content: { type: "template", template, data: { name: "张三" } },
});
await job.done();
```

## 基本规则

- 长度单位是毫米（`…Mm`），字号是磅（`…Pt`，1 pt ≈ 0.353 mm）。坐标原点在纸张左上角，x 向右、y 向下。
- 颜色写成 `#rrggbb`。
- 字段名区分大小写，未知字段报 `invalid_template`。数字必须是有限值并在下面给出的范围内。
- 出错时错误信息里有元素 ID 和字段名，例如 `element "price": fontSizePt must be 4..=200`。

最小的模板：

```json
{
  "version": 1,
  "name": "最小示例",
  "page": { "widthMm": 60, "heightMm": 40 },
  "elements": [
    { "type": "text", "id": "hello", "xMm": 5, "yMm": 5, "widthMm": 50, "heightMm": 10, "text": "你好，{{name}}" }
  ]
}
```

## 模板

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `version` | `1` | 必填，目前只有 1 |
| `name` | 文本 | 可选，最多 100 字 |
| `page` | 对象 | 纸张，见下表 |
| `elements` | 数组 | 元素，最多 500 个，按数组顺序绘制，后面的盖在前面的上面 |

### 页面 `page`

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `widthMm` | 数字 | 10–1000 mm |
| `heightMm` | 数字或 `null` | 10–2000 mm；`null` 表示连续纸，页面和内容一样长（见[连续纸小票](#连续纸小票)） |
| `background` | 对象 | 可选，套打底图（见[套打](#套打)） |

`background`：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `image` | 文本 | `data:image/png;base64,…` 或 `data:image/jpeg;base64,…`，解码后不超过 10 MB，拉伸铺满整页 |
| `opacity` | 数字 | 0–1，默认 0.5，只影响设计器里的显示 |
| `print` | 布尔 | 是否连底图一起打印，默认 `false` |

## 元素

### 通用字段

每个元素都有：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `type` | 文本 | `text`、`barcode`、`line`、`rect`、`image`、`table` |
| `id` | 文本 | 1–64 个字符，模板内唯一 |
| `name` | 文本 | 可选，设计器图层名 |
| `xMm`、`yMm` | 数字 | 元素框左上角，-1000–2000 mm |
| `widthMm`、`heightMm` | 数字 | 元素框大小，0.1–2000 mm |
| `rotation` | `0`、`90`、`180`、`270` | 绕元素框中心顺时针旋转，默认 0 |
| `hidden` | 布尔 | `true` 时不打印 |
| `visibleIf` | 文本 | 数据路径，例如 `order.cod`；值为“真”时才打印（见[数据绑定](#数据绑定)） |
| `locked` | 布尔 | 只用于设计器：画布上不能选中，打印不受影响 |

超出纸张的部分被裁掉，不报错。

### 文本 `text`

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `text` | 文本 | 必填，最多 10 000 字（填入数据之前），可含 `{{字段}}`，`\n` 换行 |
| `fontFamily` | `sans`、`serif`、`mono` | 黑体类、宋体类、等宽，默认 `sans`（见[字体](#字体)） |
| `fontSizePt` | 数字 | 4–200，默认 10 |
| `bold`、`italic`、`underline` | 布尔 | 加粗、斜体、下划线，默认都不用 |
| `align` | `left`、`center`、`right`、`justify` | 水平对齐，默认 `left` |
| `verticalAlign` | `top`、`middle`、`bottom` | 在元素框内垂直对齐，默认 `top` |
| `lineHeight` | 数字 | 行高倍数 0.8–3，默认 1.2 |
| `letterSpacingMm` | 数字 | 字间距 -2–10 mm，默认 0 |
| `wrap` | 布尔 | 默认 `true` 自动换行；`false` 时每行不换行 |
| `fit` | `clip`、`shrink`、`grow` | 文字放不下时：`clip` 裁掉（默认）；`shrink` 每次缩小 0.5 pt，直到放得下，最小 4 pt；`grow` 元素框向下增高，并把下方元素往下推（见[自动增高](#自动增高)） |
| `color` | 颜色 | 默认 `#000000` |
| `background` | 颜色 | 元素框底色，默认无 |

### 条码 `barcode`

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `symbology` | 文本 | 码制，见[条码](#条码) |
| `value` | 文本 | 必填，可含 `{{字段}}`，填入后不能为空 |
| `showText` | 布尔 | 一维码下方是否印出内容，默认 `true` |
| `textSizePt` | 数字 | 下方文字字号 4–72，默认 8 |
| `errorCorrection` | `L`、`M`、`Q`、`H` | 只用于 `qrcode`，纠错等级，默认 `M` |

### 线条 `line`

线画在元素框的中线上：横线沿水平中线横穿元素框，竖线沿垂直中线竖穿元素框。

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `direction` | `horizontal`、`vertical` | 默认 `horizontal` |
| `thicknessMm` | 数字 | 0.05–10，默认 0.3 |
| `style` | `solid`、`dashed`、`dotted` | 实线、虚线、点线，默认实线 |
| `color` | 颜色 | 默认 `#000000` |

### 矩形 `rect`

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `borderMm` | 数字 | 边框粗细 0–10，默认 0.3；0 不画边框 |
| `style` | `solid`、`dashed`、`dotted` | 边框样式，默认实线 |
| `color` | 颜色 | 边框颜色，默认 `#000000` |
| `fill` | 颜色 | 填充色，默认不填充 |
| `radiusMm` | 数字 | 圆角 0–100，默认 0 |

边框画在元素框以内。

### 图片 `image`

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `src` | 文本 | PNG 或 JPEG 的 data URL（解码后不超过 10 MB），或者一个 `{{字段}}`，其值是这样的 data URL |
| `fit` | `contain`、`cover`、`fill` | `contain` 完整放进框内、保持比例（默认）；`cover` 铺满框、保持比例、多出的裁掉；`fill` 拉伸铺满 |

助手不会下载网址，图片必须随模板或数据带过来。`{{字段}}` 填入后为空时不画这张图片；填入的不是 PNG/JPEG 的 data URL 时报 `invalid_template`。标签机和小票机只能打黑白，彩色和灰色按阈值变成黑白，照片效果可能不好。

### 表格 `table`

表格按数据里的数组逐行生成，行数不固定，所以表格总会向下增高，并把下方元素往下推（见[自动增高](#自动增高)）。

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `rows` | 文本 | 数据里行数组的路径，例如 `items` |
| `columns` | 数组 | 1–20 列，见下表 |
| `showHeader` | 布尔 | 是否印表头，默认 `true` |
| `headerBold` | 布尔 | 表头加粗，默认 `true` |
| `fontFamily` | `sans`、`serif`、`mono` | 默认 `sans` |
| `fontSizePt` | 数字 | 4–72，默认 9 |
| `borders` | `none`、`rows`、`all` | `none` 无线；`rows` 表头和每行下面一条线（默认）；`all` 每个单元格四边都有线。线宽 0.2 mm |
| `rowHeightMm` | 数字 | 最小行高 2–100 mm；不填时行高随文字 |

`columns` 里的每一列：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `header` | 文本 | 表头文字，`{{字段}}` 从整份数据取值 |
| `value` | 文本 | 单元格文字，`{{字段}}` 从这一行取值；另有 `{{$index}}`（行号，从 1 开始）和 `{{$root.路径}}`（从整份数据取值） |
| `widthMm` | 数字 | 1–1000 mm |
| `align` | `left`、`center`、`right` | 默认 `left` |

- 表格宽度等于元素框宽度，各列按 `widthMm` 的比例分配。各列宽度之和最好等于元素宽度，这样列宽就是填写的毫米数。
- 单元格内边距上下 0.5 mm、左右 1 mm，文字自动换行，顶部对齐。
- 行数组为空、找不到或不是数组时只印表头，不报错。某一行不是对象时，这一行的 `{{字段}}` 为空，`{{$index}}` 和 `{{$root.路径}}` 照常填入。

## 数据绑定

`data` 是一个对象时打印一页；是数组时每条数据（必须是对象）打印一页，按数组顺序，最多 1000 条，超过报 `too_many_pages`，空数组报 `empty_content`。不传 `data` 时打印一页，所有 `{{字段}}` 都是空的。`data` 既不是对象也不是数组时报 `invalid_template`。`copies` 把整组页面再重复几份（逐份打印）。

`{{路径}}` 换成数据里的值：

- 路径用点分隔，数组下标写数字：`{{receiver.name}}`、`{{items.0.sku}}`。花括号内首尾的空格会忽略，`{{ name }}` 和 `{{name}}` 相同。
- 文本原样填入；数字按最短的写法填入（`12`、`12.5`，不会出现 `12.0`）；布尔值填 `true` 或 `false`；其他情况（找不到、`null`、对象、数组）填空。
- 只有 `{{` 没有 `}}` 时，按原文印出。
- 能用 `{{}}` 的地方：文本的 `text`、条码的 `value`、图片的 `src`、表格列的 `header` 和 `value`。

金额、日期等格式在业务系统里先格式化成文本再传入，例如 `"price": "¥12.50"`。

`visibleIf` 写一个路径（不带花括号），值为“真”时元素才打印：非空文本、非空数组、`true`、非 0 的数字、对象都算真；空文本、空数组、`false`、`0`、`null`、找不到都算假。例如只在货到付款时印“代收货款”：`"visibleIf": "cod"`。

## 自动增高

`fit` 为 `grow` 的文本和所有表格，内容比元素框高时会向下增高。为了不和下方内容重叠，助手按下面的规则移动元素（每页单独计算）：

1. 元素按 `yMm` 从上到下处理。
2. 一个元素增高了多少，就把所有上沿不高于它原来下沿的元素（`yMm` ≥ 它的 `yMm + heightMm`）一起往下移动这么多；几处增高会累加。
3. 只有不旋转的元素会增高。和增高元素左右并排、上沿在它下沿以上的元素不会移动。

固定高度的纸张上，推出纸外的内容被裁掉，不报错，在预览里能看到。连续纸上页面随内容变长。

设计器画布上显示的是元素的原始大小，增高和移动后的效果在「预览」里看。

## 条码

一维码的条纹铺满元素框的宽度，高度是元素框高度减去下方文字的高度（`showText` 时为 `textSizePt` × 1.2）。下方文字是完整内容（含自动算出的校验位），居中印一行。

标签机和小票机上，每个最窄条纹是整数个打印点，条纹的总宽度可能比元素框略窄，靠左对齐，这样条码边缘清晰、容易扫。元素框宽一些，条纹就粗一些。

二维码（`qrcode`、`datamatrix`、`pdf417`）保持比例，在元素框内尽量放大并居中。

| `symbology` | 名称 | 内容要求 |
| --- | --- | --- |
| `code128` | Code 128 | ASCII 字符（编码 0–127），最多 80 个；自动选择编码方式，连续的数字更紧凑。不支持 GS1 |
| `code39` | Code 39 | `0-9`、大写 `A-Z`、空格和 `- . $ / + %`，最多 80 个；不要写 `*`，起止符自动加上；不加校验位 |
| `code93` | Code 93 | ASCII 字符（编码 0–127），最多 80 个；两个校验字符自动加上 |
| `codabar` | Codabar | `0-9` 和 `- $ : / . +`，最多 80 个；起止符 `A`–`D` 要么首尾都写，要么都不写（自动加 `A`…`A`） |
| `ean13` | EAN-13 | 12 位数字（自动算校验位）或 13 位数字（校验位不对时报错） |
| `ean8` | EAN-8 | 7 位或 8 位数字，规则同上 |
| `upca` | UPC-A | 11 位或 12 位数字，规则同上 |
| `upce` | UPC-E | 6 位数字（数制 0），7 位（数制 0 或 1 加 6 位），或 8 位（再加校验位，会校验） |
| `itf` | ITF（交叉 25 码） | 偶数位数字，2–80 位；奇数位报错，需要时自己在前面补 0；不加校验位 |
| `itf14` | ITF-14 | 13 位或 14 位数字，校验位规则同 EAN；不印保护框 |
| `qrcode` | 二维码 | 任意文字（UTF-8）；内容太长时报错，`errorCorrection` 越高能放的越少 |
| `datamatrix` | Data Matrix | 任意文字，ECC 200；英文数字约 1500 个以内 |
| `pdf417` | PDF417 | 任意文字，纠错等级 2，最多 90 行 × 30 列 |

内容不符合要求，或填入数据后为空，报 `invalid_barcode`，信息里有元素 ID。

**条码不带静区**（两侧的空白）。摆放时自己留出空白，否则可能扫不出来：一维码左右各至少 10 个最窄条纹宽（EAN、UPC 左 11 右 7），二维码四周 4 格，Data Matrix 1 格，PDF417 2 格。一般给一维码左右各留 3–5 mm 就够了。

## 字体

| `fontFamily` | 字体（按顺序取电脑上有的第一个） |
| --- | --- |
| `sans` | 苹方、冬青黑体、微软雅黑、Noto Sans CJK、思源黑体、文泉驿微米黑、Arial |
| `serif` | 宋体-简、华文宋体、中易宋体、Noto Serif CJK、思源宋体 |
| `mono` | SF Mono、Menlo、Consolas、DejaVu Sans Mono |

文字由运行助手的电脑排版，不依赖打印机的内置字体，中文和任意字号都能打。不同系统上的字体略有差别，Windows 上通常是微软雅黑、宋体，macOS 上是苹方、宋体-简。

## 套打

套打是在已经印好格式的纸上（快递单、发票、证书）只打印变化的内容。

1. 把空白的预印纸扫描或拍照，裁成和纸张一样的比例，作为 `page.background.image`。
2. 在设计器里对着底图摆放元素。底图只用来对位，`print` 保持 `false`，打印时不会印出底图。
3. 打一张试试。位置整体偏移时，不要改模板，在打印机上做[校准](#校准)。

`print` 为 `true` 时连底图一起打印，适合在白纸上印出完整的单据。

## 连续纸小票

`page.heightMm` 为 `null` 时是连续纸模板，适合小票：

- 页面有多长由内容决定。表格行多，小票就长；最后一个内容下面的空白自动去掉，只留 2 mm。
- 每条数据最长 1000 mm，更长的部分被裁掉。
- 打印机要在「设备 → 编辑」里把纸张设为「连续纸」，宽度填可打印宽度。小票机打完自动切纸（有切刀时）。
- `widthMm` 用打印机的可打印宽度：80 mm 小票纸一般是 72 mm，58 mm 小票纸一般是 48 mm。
- 内容从上往下排，下方的元素靠[自动增高](#自动增高)跟在表格后面。

## 校准

同一份模板在不同打印机上可能有几毫米的偏差（进纸位置、标签纸贴的位置不同）。这类偏差不要改模板，改打印机的校准，它只影响这一台打印机的所有任务。

操作员在「设备」里点打印机的「校准」：

1. 先打印校准页：上边和左边是从纸边量起的毫米标尺（1 mm、5 mm、10 mm 刻度，每 10 mm 标数字），四角离纸边 10 mm 处有十字线，中间有一个 50 × 30 mm 的方框，校准页本身也按当前校准打印。
2. 量出标尺和纸边差多少，填写偏移：正数向右、向下。
3. 方框量出来不是 50 × 30 mm 时，调横向、纵向缩放。
4. 纸装反了可以选“倒转打印”。标签机印得太淡或太深时调浓度和速度。

| 设置 | 范围 | 标签机、小票机 | 系统打印机、IPP 打印机 |
| --- | --- | --- | --- |
| 横向、纵向偏移 | -20–20 mm | 标签、文件、网页、模板、图片 | 文件、网页、模板、图片 |
| 横向、纵向缩放 | 90–110 % | 文件、网页、模板、图片；简单标签（`label`）不缩放 | 文件、网页、模板、图片 |
| 倒转打印 | 开、关 | 标签、文件、网页、模板、图片 | 文件、网页、模板、图片 |
| 浓度 | 0–15 | TSPL、ZPL、CPCL 有效，ESC/POS 小票机不支持 | 不适用 |
| 速度 | 1–14 英寸/秒 | TSPL、ZPL、CPCL 有效，ESC/POS 小票机不支持 | 不适用 |

- 原始指令（`raw`）和文本（`text`）任务原样发给打印机，不做校准。
- 偏移后推出纸外的内容被裁掉。
- 浓度、速度留空时用打印机自己的设置。
- 预览不含校准，看到的是模板本来的位置。
- 网页可以从 `printer.profile.calibration` 读到校准值，但只有操作员能修改。

## 示例

### 快递面单 100 × 150 mm

货到付款时才印代收金额，二维码里是运单号。

```json
{
  "version": 1,
  "name": "快递面单 100×150",
  "page": { "widthMm": 100, "heightMm": 150 },
  "elements": [
    { "type": "rect", "id": "frame", "xMm": 2, "yMm": 2, "widthMm": 96, "heightMm": 146, "borderMm": 0.4 },
    { "type": "text", "id": "carrier", "xMm": 5, "yMm": 5, "widthMm": 50, "heightMm": 10, "text": "{{carrier}}", "fontSizePt": 18, "bold": true, "verticalAlign": "middle" },
    { "type": "text", "id": "route", "xMm": 55, "yMm": 5, "widthMm": 40, "heightMm": 10, "text": "{{routeCode}}", "fontSizePt": 22, "bold": true, "align": "right", "verticalAlign": "middle", "fit": "shrink" },
    { "type": "line", "id": "line1", "xMm": 2, "yMm": 16, "widthMm": 96, "heightMm": 1, "thicknessMm": 0.4 },
    { "type": "barcode", "id": "waybill", "xMm": 10, "yMm": 19, "widthMm": 80, "heightMm": 20, "symbology": "code128", "value": "{{waybillNo}}", "textSizePt": 10 },
    { "type": "line", "id": "line2", "xMm": 2, "yMm": 41, "widthMm": 96, "heightMm": 1, "thicknessMm": 0.4 },
    { "type": "text", "id": "toLabel", "xMm": 5, "yMm": 44, "widthMm": 8, "heightMm": 16, "text": "收", "fontSizePt": 16, "bold": true, "verticalAlign": "middle" },
    { "type": "text", "id": "toNamePhone", "xMm": 14, "yMm": 44, "widthMm": 81, "heightMm": 6, "text": "{{receiver.name}}  {{receiver.phone}}", "fontSizePt": 12, "bold": true },
    { "type": "text", "id": "toAddress", "xMm": 14, "yMm": 50, "widthMm": 81, "heightMm": 12, "text": "{{receiver.address}}", "fontSizePt": 11, "fit": "shrink" },
    { "type": "line", "id": "line3", "xMm": 2, "yMm": 63, "widthMm": 96, "heightMm": 1, "style": "dashed" },
    { "type": "text", "id": "fromLabel", "xMm": 5, "yMm": 65, "widthMm": 8, "heightMm": 12, "text": "寄", "fontSizePt": 14, "verticalAlign": "middle" },
    { "type": "text", "id": "fromNamePhone", "xMm": 14, "yMm": 65, "widthMm": 81, "heightMm": 5, "text": "{{sender.name}}  {{sender.phone}}", "fontSizePt": 9 },
    { "type": "text", "id": "fromAddress", "xMm": 14, "yMm": 70, "widthMm": 81, "heightMm": 8, "text": "{{sender.address}}", "fontSizePt": 9, "fit": "shrink" },
    { "type": "line", "id": "line4", "xMm": 2, "yMm": 79, "widthMm": 96, "heightMm": 1, "thicknessMm": 0.4 },
    { "type": "text", "id": "goods", "xMm": 5, "yMm": 82, "widthMm": 58, "heightMm": 20, "text": "物品：{{goods}}\n重量：{{weightKg}} kg\n件数：{{pieces}}", "fontSizePt": 10, "lineHeight": 1.4 },
    { "type": "rect", "id": "codBox", "xMm": 5, "yMm": 104, "widthMm": 58, "heightMm": 12, "borderMm": 0.6, "visibleIf": "cod" },
    { "type": "text", "id": "codText", "xMm": 5, "yMm": 104, "widthMm": 58, "heightMm": 12, "text": "代收货款 {{cod}} 元", "fontSizePt": 14, "bold": true, "align": "center", "verticalAlign": "middle", "visibleIf": "cod" },
    { "type": "barcode", "id": "qr", "xMm": 67, "yMm": 82, "widthMm": 28, "heightMm": 28, "symbology": "qrcode", "value": "{{waybillNo}}" },
    { "type": "text", "id": "printedAt", "xMm": 5, "yMm": 140, "widthMm": 90, "heightMm": 5, "text": "打印时间 {{printedAt}}", "fontSizePt": 7, "align": "right", "color": "#333333" }
  ]
}
```

数据：

```json
{
  "carrier": "顺达快递",
  "routeCode": "021-A12",
  "waybillNo": "SD1234567890",
  "receiver": { "name": "李四", "phone": "139****0000", "address": "上海市浦东新区世纪大道 100 号 8 楼" },
  "sender": { "name": "混沌商城", "phone": "400-000-0000", "address": "杭州市余杭区文一西路 1 号仓库" },
  "goods": "保温杯",
  "weightKg": 0.8,
  "pieces": 1,
  "cod": 59.9,
  "printedAt": "2026-12-17 10:30"
}
```

`cod` 为 0 或不传时，代收框和金额都不打印。

### 商品标签 60 × 40 mm

一次打印多种商品，每条数据一张标签。

```json
{
  "version": 1,
  "name": "商品标签 60×40",
  "page": { "widthMm": 60, "heightMm": 40 },
  "elements": [
    { "type": "text", "id": "name", "xMm": 3, "yMm": 2.5, "widthMm": 54, "heightMm": 9, "text": "{{name}}", "fontSizePt": 11, "bold": true, "fit": "shrink" },
    { "type": "text", "id": "spec", "xMm": 3, "yMm": 11.5, "widthMm": 32, "heightMm": 5, "text": "{{spec}}", "fontSizePt": 8, "wrap": false },
    { "type": "text", "id": "price", "xMm": 33, "yMm": 10.5, "widthMm": 24, "heightMm": 8, "text": "¥{{price}}", "fontSizePt": 16, "bold": true, "align": "right", "verticalAlign": "middle" },
    { "type": "text", "id": "member", "xMm": 3, "yMm": 16.5, "widthMm": 32, "heightMm": 4, "text": "会员价 ¥{{memberPrice}}", "fontSizePt": 7, "visibleIf": "memberPrice" },
    { "type": "barcode", "id": "ean", "xMm": 7, "yMm": 21, "widthMm": 46, "heightMm": 15, "symbology": "ean13", "value": "{{ean}}", "textSizePt": 8 },
    { "type": "text", "id": "sku", "xMm": 3, "yMm": 36.5, "widthMm": 54, "heightMm": 3, "text": "货号 {{sku}}", "fontSizePt": 6, "align": "center" }
  ]
}
```

数据：

```json
[
  { "name": "混沌牌不锈钢保温杯 500ml", "spec": "500ml / 星空黑", "price": "89.00", "memberPrice": "79.00", "ean": "690123456789", "sku": "BW-500-BK" },
  { "name": "混沌牌便携咖啡杯", "spec": "350ml / 奶白", "price": "59.00", "ean": "6901234567892", "sku": "KF-350-WH" }
]
```

第一条的 `ean` 是 12 位，助手自动补上校验位；第二条没有会员价，“会员价”一行不打印。条码左右各留了 7 mm 空白作为静区。

### 80 mm 小票

连续纸，商品行数不固定，表格下面的合计和二维码跟着表格往下排。80 mm 小票纸的可打印宽度是 72 mm。

```json
{
  "version": 1,
  "name": "80mm 小票",
  "page": { "widthMm": 72, "heightMm": null },
  "elements": [
    { "type": "text", "id": "shop", "xMm": 0, "yMm": 2, "widthMm": 72, "heightMm": 8, "text": "{{shop}}", "fontSizePt": 16, "bold": true, "align": "center", "verticalAlign": "middle" },
    { "type": "text", "id": "meta", "xMm": 0, "yMm": 11, "widthMm": 72, "heightMm": 9, "text": "单号：{{orderNo}}\n时间：{{time}}", "fontSizePt": 9 },
    { "type": "line", "id": "sep1", "xMm": 0, "yMm": 21, "widthMm": 72, "heightMm": 1, "style": "dashed" },
    {
      "type": "table", "id": "items", "xMm": 0, "yMm": 23, "widthMm": 72, "heightMm": 6,
      "rows": "items", "fontSizePt": 9, "borders": "none",
      "columns": [
        { "header": "商品", "value": "{{name}}", "widthMm": 38 },
        { "header": "数量", "value": "{{qty}}", "widthMm": 12, "align": "right" },
        { "header": "金额", "value": "{{amount}}", "widthMm": 22, "align": "right" }
      ]
    },
    { "type": "line", "id": "sep2", "xMm": 0, "yMm": 30, "widthMm": 72, "heightMm": 1, "style": "dashed" },
    { "type": "text", "id": "countLabel", "xMm": 0, "yMm": 32, "widthMm": 36, "heightMm": 5, "text": "共 {{count}} 件", "fontSizePt": 9 },
    { "type": "text", "id": "total", "xMm": 36, "yMm": 32, "widthMm": 36, "heightMm": 7, "text": "合计 ¥{{total}}", "fontSizePt": 13, "bold": true, "align": "right" },
    { "type": "text", "id": "payment", "xMm": 0, "yMm": 40, "widthMm": 72, "heightMm": 5, "text": "{{payment}}", "fontSizePt": 9, "align": "right" },
    { "type": "text", "id": "note", "xMm": 0, "yMm": 46, "widthMm": 72, "heightMm": 5, "text": "备注：{{note}}", "fontSizePt": 9, "fit": "grow", "visibleIf": "note" },
    { "type": "barcode", "id": "qr", "xMm": 23, "yMm": 53, "widthMm": 26, "heightMm": 26, "symbology": "qrcode", "value": "{{invoiceUrl}}", "errorCorrection": "M" },
    { "type": "text", "id": "thanks", "xMm": 0, "yMm": 80, "widthMm": 72, "heightMm": 5, "text": "扫码开发票 · 谢谢惠顾", "fontSizePt": 9, "align": "center" }
  ]
}
```

数据：

```json
{
  "shop": "混沌便利店（文一西路店）",
  "orderNo": "20261217-0042",
  "time": "2026-12-17 10:30",
  "items": [
    { "name": "矿泉水 550ml", "qty": 2, "amount": "4.00" },
    { "name": "鲜肉大包", "qty": 3, "amount": "7.50" },
    { "name": "混沌牌便携咖啡杯 350ml 奶白", "qty": 1, "amount": "59.00" }
  ],
  "count": 6,
  "total": "70.50",
  "payment": "微信支付 ¥70.50",
  "note": "",
  "invoiceUrl": "https://example.com/invoice/20261217-0042"
}
```

表格原来只有 6 mm 高，三行商品让它增高，`sep2` 及以下的元素一起下移；`note` 为空所以不打印，二维码不会因此上移（只有增高会移动元素）。打印出的小票在“谢谢惠顾”下面留 2 mm 后切纸。

## 限制和错误

| 情况 | 结果 |
| --- | --- |
| 字段缺失、未知字段、超出范围、`id` 重复、元素超过 500 个、表格列超过 20 列、图片不是 PNG/JPEG 或超过 10 MB | `invalid_template` |
| 条码内容不符合码制，或为空 | `invalid_barcode` |
| `data` 不是对象或对象数组，或图片字段填入的不是 PNG/JPEG | `invalid_template` |
| `data` 是空数组 | `empty_content` |
| 数据超过 1000 条 | `too_many_pages` |
| 打印机不能打文档 | `documents_not_supported` |
| 网页传了 `header` / `footer` / `marginsMm` | `bad_request`（只用于 HTML） |
| 内容超出元素框或纸张 | 裁掉，不报错 |
| `{{字段}}` 在数据里找不到 | 填空，不报错 |

## 显示规则

模板转成 HTML 后由助手排版成 PDF，再按打印机类型输出：系统打印机和 IPP 打印机收到 PDF，标签机和小票机收到按打印机分辨率生成的黑白点阵。设计器画布、预览和打印用同一套规则，因此看到的就是打出的。主要规则：

- 每页 `position: relative`，大小就是 `page` 的尺寸，超出部分裁掉，背景白色。
- 元素框绝对定位在 (`xMm`, `yMm`)，大小 `widthMm` × `heightMm`，绕中心旋转 `rotation` 度；`box-sizing: border-box`，边框算在框内。
- 文本在元素框内上下排列（`verticalAlign`），`wrap` 时 `white-space: pre-wrap`，否则 `pre`；长单词和数字串也会断行。
- 图片用 `object-fit`；表格 `table-layout: fixed`、`border-collapse: collapse`。
