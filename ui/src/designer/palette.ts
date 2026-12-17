// What the toolbar can add, shared with the canvas for palette drops.

import { Barcode, Image, Minus, QrCode, Square, Table, Type, type LucideIcon } from "lucide-react";

import type { ElementType, PrintTemplate, TemplateElement } from "../api";
import { t, type DesignerMessageKey } from "../i18n/designer";
import { newElement, round } from "./state";

/** Element types plus `qrcode`, a barcode element with the QR symbology. */
export type PaletteItem = ElementType | "qrcode";

export const PALETTE: readonly PaletteItem[] = ["text", "barcode", "qrcode", "line", "rect", "image", "table"];

/** `dataTransfer` type of a palette item dragged onto the canvas. */
export const PALETTE_MIME = "application/x-oneosx-element";

const LABELS: Record<PaletteItem, DesignerMessageKey> = {
  text: "typeText",
  barcode: "typeBarcode",
  qrcode: "typeQrcode",
  line: "typeLine",
  rect: "typeRect",
  image: "typeImage",
  table: "typeTable",
};

export const PALETTE_ICONS: Record<PaletteItem, LucideIcon> = {
  text: Type,
  barcode: Barcode,
  qrcode: QrCode,
  line: Minus,
  rect: Square,
  image: Image,
  table: Table,
};

/** The palette item an element was made from (QR codes are barcodes). */
export function paletteItemOf(element: TemplateElement): PaletteItem {
  return element.type === "barcode" && element.symbology === "qrcode" ? "qrcode" : element.type;
}

export function paletteLabel(item: PaletteItem): string {
  return t(LABELS[item]);
}

export function isPaletteItem(value: string): value is PaletteItem {
  return (PALETTE as readonly string[]).includes(value);
}

/**
 * A new element for `item` with localized defaults, its box centred on (`centerXmm`, `centerYmm`)
 * and moved inside the page, so an element added while the page is scrolled out of view is never lost.
 */
export function paletteElement(
  template: PrintTemplate,
  item: PaletteItem,
  centerXmm: number,
  centerYmm: number,
): TemplateElement {
  const element = newElement(template, item === "qrcode" ? "barcode" : item, 0, 0);
  switch (element.type) {
    case "text":
      element.text = t("defaultText");
      break;
    case "barcode":
      if (item === "qrcode") {
        Object.assign(element, { symbology: "qrcode", value: "https://oneosx.com", widthMm: 20, heightMm: 20 });
      }
      break;
    case "table": {
      const [name, qty] = element.columns;
      if (name) name.header = t("defaultColumnName");
      if (qty) qty.header = t("defaultColumnQty");
      break;
    }
    default:
      break;
  }
  const { widthMm, heightMm } = template.page;
  element.xMm = round(clamp(centerXmm - element.widthMm / 2, widthMm - element.widthMm));
  element.yMm = round(clamp(centerYmm - element.heightMm / 2, (heightMm ?? Infinity) - element.heightMm));
  return element;
}

/** `value` within `0..max`; an element larger than the page sticks to its top-left corner. */
function clamp(value: number, max: number): number {
  return Math.max(0, Math.min(value, max));
}
