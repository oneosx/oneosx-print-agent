// Millimetre rulers along the top and left of the canvas. Drawn on a
// <canvas> so panning and zooming never touch the DOM; colours come from the
// theme tokens.

import { useEffect, useRef, useSyncExternalStore } from "react";

import { onThemeChange, resolvedTheme } from "../../theme";

/** Ruler thickness in CSS px. */
export const RULER_SIZE = 20;

/** Tick spacings in tenths of a millimetre (1-2-5 steps). */
const STEPS = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000, 5000, 10000];
const MIN_TICK_PX = 5;
const MIN_LABEL_PX = 46;
/** Named fonts only: some WebKit builds draw `system-ui` on a canvas with a condensed fallback. */
const RULER_FONT = '10px "SF Pro Text","Segoe UI","Helvetica Neue",Helvetica,Arial,"PingFang SC","Microsoft YaHei",sans-serif';

export interface RulerProps {
  axis: "x" | "y";
  /** Visible length in CSS px. */
  length: number;
  /** Where page 0 mm lies, in px from the ruler start. */
  origin: number;
  /** px per mm. */
  zoom: number;
  /** Page extent along this axis. */
  pageMm: number;
  /** Pointer position, mm. */
  cursor: number | null;
  /** Selection extent, mm. */
  range: readonly [number, number] | null;
}

export function Ruler({ axis, length, origin, zoom, pageMm, cursor, range }: RulerProps) {
  const ref = useRef<HTMLCanvasElement>(null);
  const theme = useSyncExternalStore(onThemeChange, () => resolvedTheme());

  useEffect(() => {
    const canvas = ref.current;
    const context = canvas?.getContext("2d");
    if (!canvas || !context || length <= 0) return;
    const dpr = window.devicePixelRatio || 1;
    const along = Math.ceil(length);
    const width = axis === "x" ? along : RULER_SIZE;
    const height = axis === "x" ? RULER_SIZE : along;
    canvas.width = Math.round(width * dpr);
    canvas.height = Math.round(height * dpr);
    canvas.style.width = `${String(width)}px`;
    canvas.style.height = `${String(height)}px`;
    context.setTransform(dpr, 0, 0, dpr, 0, 0);

    const css = getComputedStyle(canvas);
    const color = (name: string): string => css.getPropertyValue(name).trim();
    // Draw as if horizontal; the vertical ruler swaps axes.
    const rect = (a: number, b: number, across: number, size: number): void => {
      if (axis === "x") context.fillRect(a, across, b, size);
      else context.fillRect(across, a, size, b);
    };

    context.fillStyle = color("--color-surface-2");
    context.fillRect(0, 0, width, height);
    context.fillStyle = color("--color-surface");
    rect(origin, pageMm * zoom, 0, RULER_SIZE);
    if (range) {
      context.fillStyle = color("--color-accent-soft");
      rect(origin + range[0] * zoom, (range[1] - range[0]) * zoom, 0, RULER_SIZE);
    }

    const minor = STEPS.find((step) => (step / 10) * zoom >= MIN_TICK_PX) ?? 10000;
    const label =
      STEPS.find((step) => step % minor === 0 && (step / 10) * zoom >= MIN_LABEL_PX) ?? STEPS[STEPS.length - 1] ?? 10000;
    const half = (label / 2) % minor === 0 ? label / 2 : 0;
    const first = Math.floor(((-origin / zoom) * 10) / minor);
    const last = Math.ceil((((along - origin) / zoom) * 10) / minor);
    context.fillStyle = color("--color-fg-subtle");
    context.font = RULER_FONT;
    context.textBaseline = "top";
    for (let i = first; i <= last; i++) {
      const tenths = i * minor;
      const at = Math.round(origin + (tenths / 10) * zoom) + 0.5;
      const isLabel = tenths % label === 0;
      const size = isLabel ? RULER_SIZE * 0.6 : half !== 0 && tenths % half === 0 ? RULER_SIZE * 0.38 : RULER_SIZE * 0.22;
      context.globalAlpha = isLabel ? 0.75 : 0.5;
      rect(at - 0.5, 1, RULER_SIZE - size, size);
      if (!isLabel) continue;
      context.globalAlpha = 1;
      const text = String(tenths / 10);
      if (axis === "x") {
        context.fillText(text, at + 3, 3);
      } else {
        context.save();
        context.translate(3, at - 3);
        context.rotate(-Math.PI / 2);
        context.fillText(text, 0, 0);
        context.restore();
      }
    }
    context.globalAlpha = 1;

    context.fillStyle = color("--color-line-strong");
    if (axis === "x") context.fillRect(0, RULER_SIZE - 1, width, 1);
    else context.fillRect(RULER_SIZE - 1, 0, 1, height);

    if (cursor !== null) {
      context.fillStyle = color("--color-accent");
      rect(Math.round(origin + cursor * zoom), 1, 0, RULER_SIZE);
    }
  }, [axis, length, origin, zoom, pageMm, cursor, range, theme]);

  return <canvas ref={ref} aria-hidden className="block" />;
}
