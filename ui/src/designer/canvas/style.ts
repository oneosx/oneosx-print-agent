// The template HTML/CSS mapping of docs/templates.md ("Rendering"), mirrored
// from the print engine (`crates/agent/src/template`) so the canvas looks like
// the output. Every length is in CSS mm; the canvas scales the whole page.

import type { CSSProperties } from "react";

import type { ElementBase, FontFamily, LineStyle } from "../../api";

/** CSS pixels per millimetre (96 dpi). */
export const PX_PER_MM = 96 / 25.4;

export const FONT_STACKS: Readonly<Record<FontFamily, string>> = {
  sans: '"PingFang SC","Hiragino Sans GB","Microsoft YaHei","Noto Sans CJK SC","Noto Sans SC","Source Han Sans SC","WenQuanYi Micro Hei",Arial,Helvetica,sans-serif',
  serif: '"Songti SC","STSong","SimSun","Noto Serif CJK SC","Noto Serif SC","Source Han Serif SC",serif',
  mono: '"SF Mono",Menlo,Consolas,"DejaVu Sans Mono","Noto Sans Mono CJK SC",monospace',
};

/** Smallest font size `fit: "shrink"` goes down to, and its step. */
export const SHRINK_MIN_PT = 4;
export const SHRINK_STEP_PT = 0.5;

export const TABLE_DEFAULT_FONT_PT = 9;
export const TABLE_BORDER = "0.2mm solid #000";

export function mm(value: number): string {
  return `${String(value)}mm`;
}

/** `.page`: white paper; resets what the app's body would otherwise leak in (colour, font, line height). */
export function pageStyle(widthMm: number, heightMm: number): CSSProperties {
  return {
    position: "relative",
    width: mm(widthMm),
    height: mm(heightMm),
    overflow: "hidden",
    background: "#fff",
    color: "#000",
    fontFamily: "initial",
    fontSize: "16px",
    lineHeight: "normal",
    fontWeight: 400,
    letterSpacing: "normal",
    textAlign: "left",
    WebkitPrintColorAdjust: "exact",
    printColorAdjust: "exact",
    WebkitFontSmoothing: "auto",
    textRendering: "auto",
  };
}

/** The absolutely positioned box every element shares. */
export function boxStyle(element: ElementBase): CSSProperties {
  const rotation = element.rotation ?? 0;
  return {
    position: "absolute",
    boxSizing: "border-box",
    left: mm(element.xMm),
    top: mm(element.yMm),
    width: mm(element.widthMm),
    height: mm(element.heightMm),
    transform: rotation === 0 ? undefined : `rotate(${String(rotation)}deg)`,
    transformOrigin: "50% 50%",
  };
}

export function borderValue(widthMm: number, style: LineStyle | undefined, color: string | undefined): string {
  return `${mm(widthMm)} ${style ?? "solid"} ${color ?? "#000000"}`;
}
