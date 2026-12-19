# Print templates

[English](templates.md) | [简体中文](templates.zh-CN.md)

A template is JSON: the size of one sheet of paper, plus text, barcodes, lines, rectangles, images and tables placed on it. The business system only passes in data, and the agent replaces `{{field}}` with data and prints it. Label printers, receipt printers and A4 printers all use the same template.

Templates can be designed by dragging in “Templates” in the desktop app, then exported as JSON or copied as calling code; a web page can also ask the operator to design one on the spot ([`agent.design()`](sdk.md#designer)). This document is the complete reference for the template JSON; for the type definitions, see `PrintTemplate` in `sdk/js/src/types.ts`.

```js
import { connect } from "@oneosx/print-agent";

const agent = await connect();
const job = await agent.print({
  printer: printerId,
  content: { type: "template", template, data: { name: "张三" } },
});
await job.done();
```

## Basic rules

- Lengths are in millimetres (`…Mm`), and font sizes are in points (`…Pt`, 1 pt ≈ 0.353 mm). The coordinate origin is at the top-left corner of the paper, with x increasing to the right and y downwards.
- Colours are written as `#rrggbb`.
- Field names are case-sensitive; an unknown field reports `invalid_template`. Numbers must be finite and within the ranges given below.
- Error messages include the element ID and field name, for example `element "price": fontSizePt must be 4..=200`.

Minimal template:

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

## Template

| Field | Type | Description |
| --- | --- | --- |
| `version` | `1` | Required; currently only 1 |
| `name` | text | Optional, at most 100 characters |
| `page` | object | Paper, see the table below |
| `elements` | array | Elements, at most 500, drawn in array order, with later elements on top of earlier ones |

### Page `page`

| Field | Type | Description |
| --- | --- | --- |
| `widthMm` | number | 10–1000 mm |
| `heightMm` | number or `null` | 10–2000 mm; `null` means continuous roll, where the page is as long as its content (see [Continuous roll receipts](#continuous-roll-receipts)) |
| `background` | object | Optional, underlay for pre-printed forms (see [Pre-printed forms](#pre-printed-forms)) |

`background`:

| Field | Type | Description |
| --- | --- | --- |
| `image` | text | `data:image/png;base64,…` or `data:image/jpeg;base64,…`, at most 10 MB decoded, stretched to fill the whole page |
| `opacity` | number | 0–1, default 0.5, affects display in the designer only |
| `print` | boolean | Whether to print the background too, default `false` |

## Elements

### Common fields

Every element has:

| Field | Type | Description |
| --- | --- | --- |
| `type` | text | `text`, `barcode`, `line`, `rect`, `image`, `table` |
| `id` | text | 1–64 characters, unique within the template |
| `name` | text | Optional, layer name in the designer |
| `xMm`, `yMm` | number | Top-left corner of the element box, -1000–2000 mm |
| `widthMm`, `heightMm` | number | Size of the element box, 0.1–2000 mm |
| `rotation` | `0`, `90`, `180`, `270` | Clockwise rotation around the centre of the element box, default 0 |
| `hidden` | boolean | Not printed when `true` |
| `visibleIf` | text | Data path, for example `order.cod`; printed only when the value is truthy (see [Data binding](#data-binding)) |
| `locked` | boolean | Designer only: cannot be selected on the canvas; printing is unaffected |

Parts that extend beyond the paper are clipped without an error.

### Text `text`

| Field | Type | Description |
| --- | --- | --- |
| `text` | text | Required, at most 10 000 characters (before data is filled in), may contain `{{field}}`, `\n` for a line break |
| `fontFamily` | `sans`, `serif`, `mono` | Sans serif, serif, monospace, default `sans` (see [Fonts](#fonts)) |
| `fontSizePt` | number | 4–200, default 10 |
| `bold`, `italic`, `underline` | boolean | Bold, italic, underline, none by default |
| `align` | `left`, `center`, `right`, `justify` | Horizontal alignment, default `left` |
| `verticalAlign` | `top`, `middle`, `bottom` | Vertical alignment within the element box, default `top` |
| `lineHeight` | number | Line-height multiple 0.8–3, default 1.2 |
| `letterSpacingMm` | number | Letter spacing -2–10 mm, default 0 |
| `wrap` | boolean | Default `true` wraps automatically; when `false`, each line stays on one line |
| `fit` | `clip`, `shrink`, `grow` | When the text does not fit: `clip` clips it (default); `shrink` reduces it by 0.5 pt at a time until it fits, down to 4 pt; `grow` grows the element box downwards and pushes the elements below down (see [Auto-grow](#auto-grow)) |
| `color` | colour | Default `#000000` |
| `background` | colour | Element box background colour, default none |

### Barcode `barcode`

| Field | Type | Description |
| --- | --- | --- |
| `symbology` | text | Barcode symbology, see [Barcodes](#barcodes) |
| `value` | text | Required, may contain `{{field}}`, must not be empty after data is filled in |
| `showText` | boolean | Whether to print the content below a 1D barcode, default `true` |
| `textSizePt` | number | Font size of the text below, 4–72, default 8 |
| `errorCorrection` | `L`, `M`, `Q`, `H` | `qrcode` only, error correction level, default `M` |

### Line `line`

The line is drawn along the centre line of the element box: a horizontal line crosses the box along its horizontal centre line, and a vertical line crosses it along its vertical centre line.

| Field | Type | Description |
| --- | --- | --- |
| `direction` | `horizontal`, `vertical` | Default `horizontal` |
| `thicknessMm` | number | 0.05–10, default 0.3 |
| `style` | `solid`, `dashed`, `dotted` | Solid, dashed, dotted, default solid |
| `color` | colour | Default `#000000` |

### Rectangle `rect`

| Field | Type | Description |
| --- | --- | --- |
| `borderMm` | number | Border thickness 0–10, default 0.3; 0 draws no border |
| `style` | `solid`, `dashed`, `dotted` | Border style, default solid |
| `color` | colour | Border colour, default `#000000` |
| `fill` | colour | Fill colour, default none |
| `radiusMm` | number | Corner radius 0–100, default 0 |

The border is drawn inside the element box.

### Image `image`

| Field | Type | Description |
| --- | --- | --- |
| `src` | text | PNG or JPEG data URL (at most 10 MB decoded), or a `{{field}}` whose value is such a data URL |
| `fit` | `contain`, `cover`, `fill` | `contain` fits the whole image inside the box, keeping the aspect ratio (default); `cover` fills the box, keeping the aspect ratio, clipping the excess; `fill` stretches to fill the box |

The agent does not download URLs; images must be supplied with the template or the data. When a `{{field}}` resolves to an empty value, the image is not drawn; when it resolves to something that is not a PNG/JPEG data URL, the job reports `invalid_template`. Label and receipt printers print black and white only: colours and greys are converted to black and white by thresholding, so photos may not look good.

### Table `table`

The table is generated row by row from an array in the data. The number of rows is not fixed, so a table always grows downwards and pushes the elements below it down (see [Auto-grow](#auto-grow)).

| Field | Type | Description |
| --- | --- | --- |
| `rows` | text | Path to the row array in the data, for example `items` |
| `columns` | array | 1–20 columns, see the table below |
| `showHeader` | boolean | Whether to print the header, default `true` |
| `headerBold` | boolean | Bold header, default `true` |
| `fontFamily` | `sans`, `serif`, `mono` | Default `sans` |
| `fontSizePt` | number | 4–72, default 9 |
| `borders` | `none`, `rows`, `all` | `none` no lines; `rows` a line under the header and under each row (default); `all` a line on all four sides of every cell. Line width 0.2 mm |
| `rowHeightMm` | number | Minimum row height 2–100 mm; when omitted, the row height follows the text |

Each column in `columns`:

| Field | Type | Description |
| --- | --- | --- |
| `header` | text | Header text; `{{field}}` resolves against the whole data object |
| `value` | text | Cell text; `{{field}}` resolves against the current row; also `{{$index}}` (row number, starting at 1) and `{{$root.path}}` (resolves against the whole data object) |
| `widthMm` | number | 1–1000 mm |
| `align` | `left`, `center`, `right` | Default `left` |

- The table width equals the element box width; columns share it in proportion to `widthMm`. Ideally the column widths add up to the element width, so each column is exactly the millimetres entered.
- Cell padding is 0.5 mm top and bottom and 1 mm left and right; text wraps automatically and is aligned to the top.
- When the row array is empty, missing or not an array, only the header is printed, without an error. When a row is not an object, `{{field}}` in that row is empty, while `{{$index}}` and `{{$root.path}}` are filled in as usual.

## Data binding

When `data` is an object, one page is printed; when it is an array, each entry (which must be an object) prints one page, in array order, up to 1000 entries; more than that reports `too_many_pages`, and an empty array reports `empty_content`. When `data` is omitted, one page is printed with all `{{field}}` values empty. When `data` is neither an object nor an array, the job reports `invalid_template`. `copies` repeats the whole set of pages that many times (printed copy by copy).

`{{path}}` is replaced with a value from the data:

- Paths are dot-separated, with array indices written as numbers: `{{receiver.name}}`, `{{items.0.sku}}`. Leading and trailing spaces inside the braces are ignored, so `{{ name }}` is the same as `{{name}}`.
- Text is inserted as is; numbers use their shortest form (`12`, `12.5`; never `12.0`); booleans become `true` or `false`; anything else (missing, `null`, object, array) becomes empty.
- A `{{` without a matching `}}` is printed as written.
- `{{}}` can be used in: a text element's `text`, a barcode's `value`, an image's `src`, and a table column's `header` and `value`.

Format amounts, dates and similar values as text in the business system before passing them in, for example `"price": "¥12.50"`.

`visibleIf` takes a path without braces; the element is printed only when the value is truthy: non-empty text, a non-empty array, `true`, a non-zero number and an object are truthy; empty text, an empty array, `false`, `0`, `null` and a missing value are falsy. For example, to print “Cash on delivery” only for cash-on-delivery orders: `"visibleIf": "cod"`.

## Auto-grow

Text with `fit` set to `grow`, and all tables, grow downwards when their content is taller than the element box. To avoid overlapping the content below, the agent moves elements according to the following rules (calculated separately for each page):

1. Elements are processed in order of `yMm`, from top to bottom.
2. When an element grows by some amount, every element whose top edge is at or below its original bottom edge (`yMm` ≥ its `yMm + heightMm`) is moved down by that amount; multiple growths accumulate.
3. Only unrotated elements grow. Elements side by side with the growing element whose top edge is above its bottom edge do not move.

On fixed-height paper, content pushed off the page is clipped without an error and is visible in the preview. On continuous roll, the page grows with the content.

The designer canvas shows elements at their original size; see the result of growing and moving in “Preview”.

## Barcodes

For 1D barcodes, the bars fill the width of the element box; their height is the element box height minus the height of the text below (`textSizePt` × 1.2 when `showText` is enabled). The text below is the complete content (including an automatically calculated check digit), printed centred on one line.

On label and receipt printers, every narrowest bar is an integer number of print dots, so the total bar width may be slightly narrower than the element box and is left-aligned; this keeps barcode edges crisp and easy to scan. A wider element box makes the bars thicker.

2D barcodes (`qrcode`, `datamatrix`, `pdf417`) keep their aspect ratio, scaled as large as possible within the element box and centred.

| `symbology` | Name | Content requirements |
| --- | --- | --- |
| `code128` | Code 128 | ASCII characters (codes 0–127), at most 80; the encoding mode is chosen automatically, and runs of digits are more compact. GS1 is not supported |
| `code39` | Code 39 | `0-9`, uppercase `A-Z`, space and `- . $ / + %`, at most 80; do not write `*`—start/stop characters are added automatically; no check digit |
| `code93` | Code 93 | ASCII characters (codes 0–127), at most 80; two check characters are added automatically |
| `codabar` | Codabar | `0-9` and `- $ : / . +`, at most 80; start/stop characters `A`–`D` must either both be given at the start and end or neither (`A`…`A` is added automatically) |
| `ean13` | EAN-13 | 12 digits (check digit calculated automatically) or 13 digits (an incorrect check digit is an error) |
| `ean8` | EAN-8 | 7 or 8 digits, same rules as above |
| `upca` | UPC-A | 11 or 12 digits, same rules as above |
| `upce` | UPC-E | 6 digits (number system 0), 7 digits (number system 0 or 1 plus 6 digits), or 8 digits (plus a check digit, which is validated) |
| `itf` | ITF (Interleaved 2 of 5) | An even number of digits, 2–80 digits; an odd number is an error—pad with a leading 0 yourself if needed; no check digit |
| `itf14` | ITF-14 | 13 or 14 digits, check digit rules as for EAN; no bearer bars |
| `qrcode` | QR code | Any text (UTF-8); an error is reported when the content is too long, and higher `errorCorrection` leaves less capacity |
| `datamatrix` | Data Matrix | Any text, ECC 200; up to about 1500 alphanumeric characters |
| `pdf417` | PDF417 | Any text, error correction level 2, at most 90 rows × 30 columns |

Content that does not meet the requirements, or is empty after data is filled in, reports `invalid_barcode`; the message includes the element ID.

**Barcodes do not include a quiet zone** (blank space on either side). Leave space when placing them, or they may fail to scan: at least 10 narrowest bar widths on each side of a 1D barcode (EAN and UPC: 11 on the left, 7 on the right), 4 modules around a QR code, 1 module for Data Matrix and 2 modules for PDF417. In practice, leaving 3–5 mm on each side of a 1D barcode is usually enough.

## Fonts

| `fontFamily` | Fonts (the first one installed on the computer, in order) |
| --- | --- |
| `sans` | PingFang SC, Hiragino Sans GB, Microsoft YaHei, Noto Sans CJK, Source Han Sans, WenQuanYi Micro Hei, Arial |
| `serif` | Songti SC, STSong, SimSun, Noto Serif CJK, Source Han Serif |
| `mono` | SF Mono, Menlo, Consolas, DejaVu Sans Mono |

Text is laid out by the computer running the agent and does not rely on the printer's built-in fonts, so Chinese text can be printed at any size. Fonts differ slightly between systems: Windows usually uses Microsoft YaHei and SimSun, and macOS uses PingFang SC and Songti SC.

## Pre-printed forms

Printing on pre-printed forms means printing only the variable content onto paper that already has a printed layout (waybills, invoices, certificates).

1. Scan or photograph a blank pre-printed form, crop it to the same aspect ratio as the paper, and use it as `page.background.image`.
2. Place elements over the background in the designer. The background is only for alignment; keep `print` set to `false`, and it will not be printed.
3. Print one to try. If everything is offset, do not change the template; [calibrate](#calibration) the printer instead.

When `print` is `true`, the background is printed too, which is suitable for printing a complete document on blank paper.

## Continuous roll receipts

When `page.heightMm` is `null`, the template is a continuous roll template, suitable for receipts:

- The page length is determined by the content. More table rows make a longer receipt; blank space below the last content is removed automatically, leaving 2 mm.
- Each record is at most 1000 mm long; anything longer is clipped.
- In “Printers → Edit”, set the printer's media to “Roll” and enter the printable width. Receipt printers cut the paper automatically after printing (when they have a cutter).
- Set `widthMm` to the printer's printable width: 80 mm receipt paper is usually 72 mm, and 58 mm receipt paper is usually 48 mm.
- Content flows from top to bottom; elements below follow the table via [Auto-grow](#auto-grow).

## Calibration

The same template may be off by a few millimetres on different printers (paper feed position, where the label is stuck). Do not change the template for this; change the printer's calibration, which affects all jobs on that printer only.

In “Printers”, the operator clicks “Calibrate” on the printer:

1. First print the calibration page: the top and left edges have millimetre rulers measured from the paper edge (ticks at 1 mm, 5 mm and 10 mm, numbered every 10 mm), there are crosshairs 10 mm from the paper edge at each corner, and a 50 × 30 mm rectangle in the centre. The calibration page itself is printed using the current calibration.
2. Measure how far the rulers are from the paper edge and enter the offset: positive moves right and down.
3. If the rectangle does not measure 50 × 30 mm, adjust the horizontal and vertical scale.
4. If the paper is loaded the other way round, select “Print upside down”. If label printing is too light or too dark, adjust darkness and speed.

| Setting | Range | Label and receipt printers | System and IPP printers |
| --- | --- | --- | --- |
| Horizontal and vertical offset | -20–20 mm | Labels, documents, web pages, templates, images | Documents, web pages, templates, images |
| Horizontal and vertical scale | 90–110 % | Documents, web pages, templates, images; simple labels (`label`) are not scaled | Documents, web pages, templates, images |
| Print upside down | On, off | Labels, documents, web pages, templates, images | Documents, web pages, templates, images |
| Darkness | 0–15 | TSPL, ZPL and CPCL only; not supported by ESC/POS receipt printers | Not applicable |
| Speed | 1–14 in/s | TSPL, ZPL and CPCL only; not supported by ESC/POS receipt printers | Not applicable |

- `raw` and `text` jobs are sent to the printer unchanged, with no calibration.
- Content pushed off the page by an offset is clipped.
- When darkness and speed are left blank, the printer's own settings are used.
- The preview does not include calibration; it shows the template at its original position.
- A web page can read the calibration values from `printer.profile.calibration`, but only the operator can change them.

## Examples

### Waybill 100 × 150 mm

The cash-on-delivery amount is printed only for cash-on-delivery orders; the QR code contains the waybill number.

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

Data:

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

When `cod` is 0 or omitted, neither the cash-on-delivery box nor the amount is printed.

### Product label 60 × 40 mm

Print several products at once; each record prints one label.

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

Data:

```json
[
  { "name": "混沌牌不锈钢保温杯 500ml", "spec": "500ml / 星空黑", "price": "89.00", "memberPrice": "79.00", "ean": "690123456789", "sku": "BW-500-BK" },
  { "name": "混沌牌便携咖啡杯", "spec": "350ml / 奶白", "price": "59.00", "ean": "6901234567892", "sku": "KF-350-WH" }
]
```

The first `ean` has 12 digits, so the agent adds the check digit automatically; the second has no member price, so the member-price line is not printed. The barcode has 7 mm of blank space on each side as a quiet zone.

### 80 mm receipt

Continuous roll with a variable number of item rows; the total and QR code below the table move down with the table. The printable width of 80 mm receipt paper is 72 mm.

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

Data:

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

The table was originally only 6 mm high; three item rows make it grow, moving `sep2` and the elements below it down as well. `note` is empty, so it is not printed, and the QR code does not move up because of that (only growing moves elements). The printed receipt leaves 2 mm below the last line and then cuts the paper.

## Limits and errors

| Case | Result |
| --- | --- |
| Missing fields, unknown fields, out-of-range values, duplicate `id`, more than 500 elements, more than 20 table columns, image not PNG/JPEG or larger than 10 MB | `invalid_template` |
| Barcode content does not meet the symbology's requirements, or is empty | `invalid_barcode` |
| `data` is not an object or an array of objects, or an image field resolves to something that is not PNG/JPEG | `invalid_template` |
| `data` is an empty array | `empty_content` |
| More than 1000 records | `too_many_pages` |
| Printer cannot print documents | `documents_not_supported` |
| Web page passed `header` / `footer` / `marginsMm` | `bad_request` (HTML only) |
| Content exceeds the element box or the paper | Clipped, no error |
| `{{field}}` is missing from the data | Empty, no error |

## Rendering rules

The template is converted to HTML, laid out as a PDF by the agent, and then output according to the printer type: system and IPP printers receive a PDF, while label and receipt printers receive a black-and-white bitmap generated at the printer's resolution. The designer canvas, preview and print use the same rules, so what you see is what prints. Main rules:

- Each page has `position: relative` and is the size of `page`; overflow is clipped and the background is white.
- The element box is absolutely positioned at (`xMm`, `yMm`) with size `widthMm` × `heightMm`, rotated around its centre by `rotation` degrees; `box-sizing: border-box` keeps borders inside the box.
- Text is aligned vertically inside the element box (`verticalAlign`); with `wrap` enabled, `white-space: pre-wrap`, otherwise `pre`. Long words and runs of digits wrap as well.
- Images use `object-fit`; tables use `table-layout: fixed` and `border-collapse: collapse`.
