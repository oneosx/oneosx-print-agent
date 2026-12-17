// Canvas geometry in page millimetres. Rotation is a multiple of 90° about
// the box centre, so every element's footprint on the page stays an
// axis-aligned box: hit tests, snapping and resizing work on footprints.

import type { ElementBase, TemplateElement } from "../../api";
import { round } from "../state";

export interface Box {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** Smallest element side, the model's lower bound. */
export const MIN_SIZE_MM = 0.1;

export type Handle = "n" | "s" | "e" | "w" | "ne" | "nw" | "se" | "sw";

export const HANDLES: readonly Handle[] = ["nw", "n", "ne", "e", "se", "s", "sw", "w"];

/** The area an element covers on the page. */
export function footprint(element: ElementBase): Box {
  if (element.rotation !== 90 && element.rotation !== 270) {
    return { x: element.xMm, y: element.yMm, w: element.widthMm, h: element.heightMm };
  }
  const cx = element.xMm + element.widthMm / 2;
  const cy = element.yMm + element.heightMm / 2;
  return { x: cx - element.heightMm / 2, y: cy - element.widthMm / 2, w: element.heightMm, h: element.widthMm };
}

/** Box fields (rounded to 0.1 mm) that give `element` the footprint `box`. */
export function boxFields(
  element: ElementBase,
  box: Box,
): { xMm: number; yMm: number; widthMm: number; heightMm: number } {
  const turned = element.rotation === 90 || element.rotation === 270;
  const widthMm = Math.max(MIN_SIZE_MM, round(turned ? box.h : box.w));
  const heightMm = Math.max(MIN_SIZE_MM, round(turned ? box.w : box.h));
  return {
    xMm: round(box.x + box.w / 2 - widthMm / 2),
    yMm: round(box.y + box.h / 2 - heightMm / 2),
    widthMm,
    heightMm,
  };
}

export function unionBox(boxes: readonly Box[]): Box | null {
  if (boxes.length === 0) return null;
  let left = Infinity;
  let top = Infinity;
  let right = -Infinity;
  let bottom = -Infinity;
  for (const box of boxes) {
    left = Math.min(left, box.x);
    top = Math.min(top, box.y);
    right = Math.max(right, box.x + box.w);
    bottom = Math.max(bottom, box.y + box.h);
  }
  return { x: left, y: top, w: right - left, h: bottom - top };
}

export function containsPoint(box: Box, x: number, y: number, tolerance: number): boolean {
  return (
    x >= box.x - tolerance && x <= box.x + box.w + tolerance && y >= box.y - tolerance && y <= box.y + box.h + tolerance
  );
}

export function intersects(a: Box, b: Box): boolean {
  return a.x <= b.x + b.w && b.x <= a.x + a.w && a.y <= b.y + b.h && b.y <= a.y + a.h;
}

/** Topmost element under the point that the canvas lets the user pick (not locked, not hidden). */
export function hitTest(
  elements: readonly TemplateElement[],
  x: number,
  y: number,
  tolerance: number,
): TemplateElement | undefined {
  for (let i = elements.length - 1; i >= 0; i--) {
    const element = elements[i];
    if (element === undefined || element.locked === true || element.hidden === true) continue;
    if (containsPoint(footprint(element), x, y, tolerance)) return element;
  }
  return undefined;
}

// ---------------------------------------------------------------------------
// Snapping

/** A line elements can snap to, spanning `lo..hi` along the other axis. */
export interface SnapLine {
  pos: number;
  lo: number;
  hi: number;
}

export interface SnapTargets {
  x: SnapLine[];
  y: SnapLine[];
}

/** A smart guide to draw, in page mm. */
export interface Guide {
  axis: "x" | "y";
  pos: number;
  from: number;
  to: number;
}

/** Edges and centres of the page and of every visible element not in `exclude`. */
export function snapTargets(
  elements: readonly TemplateElement[],
  exclude: ReadonlySet<string>,
  pageWidthMm: number,
  pageHeightMm: number,
): SnapTargets {
  const targets: SnapTargets = { x: [], y: [] };
  const add = (box: Box): void => {
    for (const pos of [box.x, box.x + box.w / 2, box.x + box.w]) targets.x.push({ pos, lo: box.y, hi: box.y + box.h });
    for (const pos of [box.y, box.y + box.h / 2, box.y + box.h]) targets.y.push({ pos, lo: box.x, hi: box.x + box.w });
  };
  add({ x: 0, y: 0, w: pageWidthMm, h: pageHeightMm });
  for (const element of elements) {
    if (element.hidden !== true && !exclude.has(element.id)) add(footprint(element));
  }
  return targets;
}

/**
 * Offset that brings the nearest of `edges` onto a target line within
 * `threshold`; failing that, the offset that puts `edges[0]` on the grid
 * (`grid` mm, or 0 when there is no grid).
 */
export function snapOffset(edges: readonly number[], lines: readonly SnapLine[], threshold: number, grid: number | null): number {
  let best: number | null = null;
  for (const edge of edges) {
    for (const line of lines) {
      const offset = line.pos - edge;
      if (Math.abs(offset) <= threshold && (best === null || Math.abs(offset) < Math.abs(best))) best = offset;
    }
  }
  if (best !== null) return best;
  const first = edges[0];
  if (grid === null || first === undefined) return 0;
  return Math.round(first / grid) * grid - first;
}

/** Guides for every edge or centre of `box` that lies on a target. */
export function guidesFor(box: Box, targets: SnapTargets): Guide[] {
  const guides: Guide[] = [];
  const collect = (axis: "x" | "y", edges: number[], lines: SnapLine[], lo: number, hi: number): void => {
    for (const edge of edges) {
      for (const line of lines) {
        if (Math.abs(line.pos - edge) > 1e-6) continue;
        const existing = guides.find((guide) => guide.axis === axis && Math.abs(guide.pos - line.pos) <= 1e-6);
        if (existing) {
          existing.from = Math.min(existing.from, line.lo);
          existing.to = Math.max(existing.to, line.hi);
        } else {
          guides.push({ axis, pos: line.pos, from: Math.min(lo, line.lo), to: Math.max(hi, line.hi) });
        }
      }
    }
  };
  collect("x", [box.x, box.x + box.w / 2, box.x + box.w], targets.x, box.y, box.y + box.h);
  collect("y", [box.y, box.y + box.h / 2, box.y + box.h], targets.y, box.x, box.x + box.w);
  return guides;
}

// ---------------------------------------------------------------------------
// Resizing

export interface ResizeInput {
  /** Footprint (of one element or the whole selection) when the gesture started. */
  start: Box;
  handle: Handle;
  /** Pointer movement since the gesture started. */
  dx: number;
  dy: number;
  keepAspect: boolean;
  /** Moves a dragged edge onto a guide or the grid; identity without snapping. */
  snapX: (edge: number) => number;
  snapY: (edge: number) => number;
}

/** The new footprint; the edge or corner opposite the handle stays put. */
export function resizeBox({ start, handle, dx, dy, keepAspect, snapX, snapY }: ResizeInput): Box {
  const west = handle.includes("w");
  const east = handle.includes("e");
  const north = handle.includes("n");
  const south = handle.includes("s");
  let left = start.x;
  let right = start.x + start.w;
  let top = start.y;
  let bottom = start.y + start.h;
  if (west) left = Math.min(snapX(left + dx), right - MIN_SIZE_MM);
  if (east) right = Math.max(snapX(right + dx), left + MIN_SIZE_MM);
  if (north) top = Math.min(snapY(top + dy), bottom - MIN_SIZE_MM);
  if (south) bottom = Math.max(snapY(bottom + dy), top + MIN_SIZE_MM);
  if (!keepAspect || start.w <= 0 || start.h <= 0) return { x: left, y: top, w: right - left, h: bottom - top };

  const horizontal = west || east;
  const vertical = north || south;
  const scaleX = (right - left) / start.w;
  const scaleY = (bottom - top) / start.h;
  // Corners follow whichever side moved more; edges scale the other side about the centre.
  const scale =
    horizontal && vertical ? (Math.abs(scaleX - 1) >= Math.abs(scaleY - 1) ? scaleX : scaleY) : horizontal ? scaleX : scaleY;
  const w = Math.max(MIN_SIZE_MM, start.w * scale);
  const h = Math.max(MIN_SIZE_MM, start.h * scale);
  const x = west ? start.x + start.w - w : east ? start.x : start.x + (start.w - w) / 2;
  const y = north ? start.y + start.h - h : south ? start.y : start.y + (start.h - h) / 2;
  return { x, y, w, h };
}

/** Maps `box` from the `from` frame into the `to` frame (a resized selection). */
export function mapBox(box: Box, from: Box, to: Box): Box {
  const sx = from.w > 0 ? to.w / from.w : 1;
  const sy = from.h > 0 ? to.h / from.h : 1;
  return { x: to.x + (box.x - from.x) * sx, y: to.y + (box.y - from.y) * sy, w: box.w * sx, h: box.h * sy };
}
