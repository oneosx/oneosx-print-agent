// Renders one template element exactly like the print HTML (see style.ts).
// Pure: everything comes from props; `data` undefined shows the raw
// placeholders, otherwise placeholders are bound to it.

import { ImageIcon } from "lucide-react";
import { memo, useLayoutEffect, useRef, type CSSProperties } from "react";

import type {
  BarcodeElement,
  BarcodeRequest,
  BarcodeSymbology,
  ImageElement,
  LineElement,
  RectElement,
  TableElement,
  TemplateElement,
  TextElement,
} from "../../api";
import { t } from "../../i18n/designer";
import { bind, lookup } from "../state";
import { useBarcode } from "./barcode";
import {
  borderValue,
  boxStyle,
  FONT_STACKS,
  mm,
  SHRINK_MIN_PT,
  SHRINK_STEP_PT,
  TABLE_BORDER,
  TABLE_DEFAULT_FONT_PT,
} from "./style";

export interface ElementViewProps {
  element: TemplateElement;
  /** Data the placeholders bind to; `undefined` shows them as typed. */
  data?: unknown;
  /** Drawn translucent (e.g. its `visibleIf` fails for the sample data). */
  faded?: boolean;
}

/** One element, positioned in mm inside a `.page`-styled parent. */
export const ElementView = memo(function ElementView({ element, data, faded = false }: ElementViewProps) {
  const style: CSSProperties = { ...boxStyle(element), opacity: faded ? 0.25 : undefined };
  switch (element.type) {
    case "text":
      return <TextView element={element} data={data} style={style} />;
    case "barcode":
      return (
        <div data-element-id={element.id} style={style}>
          <BarcodeView element={element} data={data} />
        </div>
      );
    case "line":
      return (
        <div data-element-id={element.id} style={style}>
          <div style={lineStyle(element)} />
        </div>
      );
    case "rect":
      return <div data-element-id={element.id} style={{ ...style, ...rectStyle(element) }} />;
    case "image":
      return (
        <div data-element-id={element.id} style={style}>
          <ImageView element={element} data={data} />
        </div>
      );
    case "table":
      return (
        <div data-element-id={element.id} style={{ ...style, overflow: "hidden" }}>
          <TableView element={element} data={data} />
        </div>
      );
  }
});

function bound(text: string, data: unknown): string {
  return data === undefined ? text : bind(text, data);
}

// ---------------------------------------------------------------------------
// Text

const JUSTIFY = { top: "flex-start", middle: "center", bottom: "flex-end" } as const;

function TextView({ element, data, style }: { element: TextElement; data: unknown; style: CSSProperties }) {
  const box = useRef<HTMLDivElement>(null);
  const inner = useRef<HTMLDivElement>(null);
  const text = bound(element.text, data);
  const sizePt = element.fontSizePt ?? 10;

  // fit: "shrink" — 0.5 pt steps down to 4 pt until the text fits the box.
  useLayoutEffect(() => {
    const outer = box.current;
    const content = inner.current;
    if (outer === null || content === null) return;
    content.style.fontSize = `${String(sizePt)}pt`;
    if (element.fit !== "shrink") return;
    let current = sizePt;
    while (
      current > SHRINK_MIN_PT &&
      (content.scrollHeight > outer.clientHeight + 0.5 || content.scrollWidth > outer.clientWidth + 0.5)
    ) {
      current = Math.max(SHRINK_MIN_PT, current - SHRINK_STEP_PT);
      content.style.fontSize = `${String(current)}pt`;
    }
  });

  return (
    <div
      ref={box}
      data-element-id={element.id}
      style={{
        ...style,
        display: "flex",
        flexDirection: "column",
        justifyContent: JUSTIFY[element.verticalAlign ?? "top"],
        overflow: "hidden",
        background: element.background,
        // Designer only: an empty text box would be invisible.
        outline: text === "" ? "0.2mm dashed #c4c9d2" : undefined,
        outlineOffset: "-0.2mm",
      }}
    >
      <div
        ref={inner}
        style={{
          fontFamily: FONT_STACKS[element.fontFamily ?? "sans"],
          fontSize: `${String(sizePt)}pt`,
          lineHeight: element.lineHeight ?? 1.2,
          fontWeight: element.bold === true ? 700 : 400,
          fontStyle: element.italic === true ? "italic" : "normal",
          textDecoration: element.underline === true ? "underline" : "none",
          textAlign: element.align ?? "left",
          letterSpacing: mm(element.letterSpacingMm ?? 0),
          color: element.color ?? "#000000",
          whiteSpace: element.wrap === false ? "pre" : "pre-wrap",
          overflowWrap: "anywhere",
        }}
      >
        {text}
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Barcode

const TWO_D: Partial<Record<BarcodeSymbology, true>> = { qrcode: true, datamatrix: true, pdf417: true };

const FILL: CSSProperties = { position: "absolute", inset: 0 };

function BarcodeView({ element, data }: { element: BarcodeElement; data: unknown }) {
  const value = bound(element.value, data);
  const placeholder = value.includes("{{");
  let request: BarcodeRequest | null = null;
  if (!placeholder && value !== "") {
    request = {
      symbology: element.symbology,
      value,
      widthMm: element.widthMm,
      heightMm: element.heightMm,
    };
    if (element.showText !== undefined) request.showText = element.showText;
    if (element.textSizePt !== undefined) request.textSizePt = element.textSizePt;
    if (element.errorCorrection !== undefined) request.errorCorrection = element.errorCorrection;
  }
  const result = useBarcode(element.id, request);

  const twoD = TWO_D[element.symbology] === true;
  if (placeholder) return <BarcodePlaceholder twoD={twoD} label={value} />;
  if (request === null || (result !== undefined && !("svg" in result))) {
    return (
      <div
        style={{
          ...FILL,
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
          padding: "0.5mm",
          border: "0.3mm dashed #e1474d",
          background: "#fdeeee",
          color: "#c4262d",
          fontFamily: FONT_STACKS.sans,
          fontSize: `min(2.6mm, ${mm(element.heightMm * 0.35)})`,
          lineHeight: 1.2,
          textAlign: "center",
          overflow: "hidden",
        }}
      >
        {t("canvasBarcodeInvalid")}
      </div>
    );
  }
  if (result === undefined) return <BarcodePlaceholder twoD={twoD} label="" />;
  return (
    <div
      style={{ width: "100%", height: "100%" }}
      className="[&>svg]:block [&>svg]:h-full [&>svg]:w-full"
      // The SVG comes from the agent's own barcode generator.
      dangerouslySetInnerHTML={{ __html: result.svg }}
    />
  );
}

/** Stand-in while the value is a placeholder (or loading): faint bars and the field name. */
function BarcodePlaceholder({ twoD, label }: { twoD: boolean; label: string }) {
  return (
    <div style={{ ...FILL, overflow: "hidden" }}>
      <div
        style={{
          ...FILL,
          opacity: 0.22,
          backgroundImage: twoD
            ? "conic-gradient(#000 25%, transparent 0 50%, #000 0 75%, transparent 0)"
            : "repeating-linear-gradient(90deg, #000 0 0.4mm, transparent 0.4mm 0.9mm, #000 0.9mm 1.5mm, transparent 1.5mm 1.9mm, #000 1.9mm 2.1mm, transparent 2.1mm 2.8mm)",
          backgroundSize: twoD ? "2mm 2mm" : undefined,
        }}
      />
      {label !== "" && (
        <div style={{ ...FILL, display: "flex", alignItems: "center", justifyContent: "center", padding: "0.5mm" }}>
          <span
            style={{
              maxWidth: "100%",
              overflow: "hidden",
              textOverflow: "ellipsis",
              whiteSpace: "nowrap",
              padding: "0.3mm 1mm",
              borderRadius: "0.6mm",
              background: "#fff",
              color: "#3149a8",
              fontFamily: FONT_STACKS.mono,
              fontSize: "2.4mm",
              lineHeight: 1.3,
            }}
          >
            {label}
          </span>
        </div>
      )}
    </div>
  );
}

// ---------------------------------------------------------------------------
// Line, rectangle, image

function lineStyle(element: LineElement): CSSProperties {
  const border = borderValue(element.thicknessMm ?? 0.3, element.style, element.color);
  return element.direction === "vertical"
    ? { position: "absolute", left: "50%", top: 0, height: "100%", borderLeft: border, transform: "translateX(-50%)" }
    : { position: "absolute", top: "50%", left: 0, width: "100%", borderTop: border, transform: "translateY(-50%)" };
}

function rectStyle(element: RectElement): CSSProperties {
  return {
    border: borderValue(element.borderMm ?? 0.3, element.style, element.color),
    borderRadius: mm(element.radiusMm ?? 0),
    background: element.fill ?? "transparent",
  };
}

function ImageView({ element, data }: { element: ImageElement; data: unknown }) {
  const src = bound(element.src, data);
  if (/^data:image\/(png|jpeg);base64,/i.test(src)) {
    return (
      <img
        src={src}
        alt=""
        draggable={false}
        style={{ display: "block", width: "100%", height: "100%", maxWidth: "none", objectFit: element.fit ?? "contain" }}
      />
    );
  }
  return (
    <div
      style={{
        ...FILL,
        display: "flex",
        alignItems: "center",
        justifyContent: "center",
        background: "#f1f3f6",
        outline: "0.2mm dashed #c4c9d2",
        outlineOffset: "-0.2mm",
        color: "#9aa1ad",
      }}
    >
      <ImageIcon style={{ width: "min(8mm, 45%)", height: "min(8mm, 45%)" }} strokeWidth={1.5} aria-hidden />
    </div>
  );
}

// ---------------------------------------------------------------------------
// Table

function rowContext(row: unknown, index: number, root: unknown): Record<string, unknown> {
  const fields = row !== null && typeof row === "object" && !Array.isArray(row) ? (row as Record<string, unknown>) : {};
  return { ...fields, $index: index + 1, $root: root };
}

function TableView({ element, data }: { element: TableElement; data: unknown }) {
  const borders = element.borders ?? "rows";
  const headerBold = element.headerBold ?? true;
  const rowHeight = element.rowHeightMm ?? 0;
  const rowStyle: CSSProperties = {
    height: rowHeight > 0 ? mm(rowHeight) : undefined,
    borderBottom: borders === "rows" ? TABLE_BORDER : undefined,
  };
  const cellStyle = (align: "left" | "center" | "right" | undefined, bold: boolean): CSSProperties => ({
    padding: "0.5mm 1mm",
    verticalAlign: "top",
    overflowWrap: "anywhere",
    whiteSpace: "pre-wrap",
    textAlign: align ?? "left",
    fontWeight: bold ? 700 : 400,
    border: borders === "all" ? TABLE_BORDER : undefined,
  });
  let rows: string[][];
  if (data === undefined) {
    rows = [element.columns.map((column) => column.value)];
  } else {
    const records = lookup(data, element.rows);
    rows = Array.isArray(records)
      ? records.map((record, index) => {
          const context = rowContext(record, index, data);
          return element.columns.map((column) => bind(column.value, context));
        })
      : [];
  }
  return (
    <table
      style={{
        width: "100%",
        borderCollapse: "collapse",
        tableLayout: "fixed",
        fontFamily: FONT_STACKS[element.fontFamily ?? "sans"],
        fontSize: `${String(element.fontSizePt ?? TABLE_DEFAULT_FONT_PT)}pt`,
      }}
    >
      <colgroup>
        {element.columns.map((column, index) => (
          <col key={index} style={{ width: mm(column.widthMm) }} />
        ))}
      </colgroup>
      {element.showHeader !== false && (
        <thead>
          <tr style={rowStyle}>
            {element.columns.map((column, index) => (
              <th key={index} style={cellStyle(column.align, headerBold)}>
                {bound(column.header, data)}
              </th>
            ))}
          </tr>
        </thead>
      )}
      <tbody>
        {rows.map((cells, row) => (
          <tr key={row} style={rowStyle}>
            {cells.map((cell, index) => (
              <td key={index} style={cellStyle(element.columns[index]?.align, false)}>
                {cell}
              </td>
            ))}
          </tr>
        ))}
      </tbody>
    </table>
  );
}
