// The designer canvas: the page at `state.zoom` px/mm with rulers, grid,
// selection, smart guides, transforms, keyboard shortcuts and a context menu.
//
// Pan and zoom only change transforms. Drags preview with the CSS
// `translate` property on the dragged elements and commit once on release;
// resizes and rotations update the store live inside one undo gesture.

import { RotateCw, ScrollText } from "lucide-react";
import {
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent,
  type PointerEvent,
  type Ref,
} from "react";
import { flushSync } from "react-dom";

import type { PrintTemplate, Rotation, TemplateElement } from "../../api";
import { lang } from "../../i18n";
import { t } from "../../i18n/designer";
import { isPaletteItem, PALETTE_MIME, paletteElement } from "../palette";
import {
  MAX_ZOOM,
  MIN_ZOOM,
  round,
  sampleRecord,
  useDesigner,
  type DesignerState,
  type ElementPatch,
} from "../state";
import {
  copySelection,
  cutSelection,
  deleteSelection,
  duplicateSelection,
  hasClipboard,
  pasteClipboard,
} from "./commands";
import { ContextMenu, type MenuEntry } from "./ContextMenu";
import {
  boxFields,
  footprint,
  guidesFor,
  HANDLES,
  hitTest,
  intersects,
  mapBox,
  resizeBox,
  snapOffset,
  snapTargets,
  unionBox,
  containsPoint,
  type Box,
  type Guide,
  type Handle,
  type SnapTargets,
} from "./geometry";
import { PageView } from "./PageView";
import { Ruler, RULER_SIZE } from "./Rulers";
import { PX_PER_MM } from "./style";
import { ViewBar } from "./ViewBar";

export interface CanvasHandle {
  /** Zooms so the whole page (continuous: its width) fits the window. */
  fit(): void;
  /** Page point at the centre of the visible area, for inserting elements. */
  centerMm(): { xMm: number; yMm: number };
  /** Gives the canvas keyboard focus so its shortcuts apply. */
  focus(): void;
}

/** Page origin on screen (px from the viewport's top-left) at `zoom` px/mm. */
interface View {
  zoom: number;
  x: number;
  y: number;
}

interface Size {
  w: number;
  h: number;
}

interface Point {
  x: number;
  y: number;
}

type Gesture =
  | { kind: "pan"; startX: number; startY: number; view: View }
  | { kind: "marquee"; start: Point; base: readonly string[]; last: string }
  | {
      kind: "move";
      start: Point;
      ids: string[];
      group: Box;
      targets: SnapTargets;
      moved: boolean;
      /** Clicked a member of a multi-selection: selects just it unless the pointer moves. */
      clickSelect: string | null;
      dx: number;
      dy: number;
    }
  | {
      kind: "resize";
      start: Point;
      handle: Handle;
      group: Box;
      items: { element: TemplateElement; box: Box }[];
      targets: SnapTargets;
      begun: boolean;
    }
  | {
      kind: "rotate";
      center: Point;
      startAngle: number;
      items: { id: string; rotation: Rotation }[];
      turns: number;
      begun: boolean;
    };

const FIT_MARGIN_PX = 32;
const ZOOM_STEP = 1.25;
/** Snapping reach, in screen px. */
const SNAP_PX = 6;
/** Extra reach for picking thin elements, in screen px. */
const HIT_PX = 3;
/** Pointer travel before a press becomes a drag, in screen px. */
const DRAG_PX = 3;
/** Page area kept on screen when panning, in px. */
const KEEP_VISIBLE_PX = 48;
const PREFS_KEY = "oneosx.designer.canvas";

const HANDLE_CURSORS: Record<Handle, string> = {
  n: "ns-resize",
  s: "ns-resize",
  e: "ew-resize",
  w: "ew-resize",
  ne: "nesw-resize",
  sw: "nesw-resize",
  nw: "nwse-resize",
  se: "nwse-resize",
};

const HANDLE_ANCHORS: Record<Handle, readonly [number, number]> = {
  nw: [0, 0],
  n: [0.5, 0],
  ne: [1, 0],
  e: [1, 0.5],
  se: [1, 1],
  s: [0.5, 1],
  sw: [0, 1],
  w: [0, 0.5],
};

const IS_MAC = /Mac|iPhone|iPad/.test(navigator.userAgent);
const MOD = IS_MAC ? "⌘" : "Ctrl+";

const clampZoom = (zoom: number): number => Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, zoom));

/** Grid spacing in mm for a zoom: 1, 5 or 10 mm, whichever is at least 6 px apart. */
function gridStep(zoom: number): number {
  if (zoom >= 6) return 1;
  return zoom * 5 >= 6 ? 5 : 10;
}

/** Height drawn for the page; a continuous roll shows its content plus room below. */
function displayHeight(template: PrintTemplate): number {
  if (template.page.heightMm !== null) return template.page.heightMm;
  let bottom = 0;
  for (const element of template.elements) {
    const box = footprint(element);
    bottom = Math.max(bottom, box.y + box.h);
  }
  return Math.ceil(Math.max(bottom + 40, template.page.widthMm * 1.5, 120) / 10) * 10;
}

/** Keeps some of the page on screen. */
function clampView(view: View, size: Size, widthMm: number, heightMm: number): View {
  const w = widthMm * view.zoom;
  const h = heightMm * view.zoom;
  return {
    zoom: view.zoom,
    x: Math.min(Math.max(view.x, KEEP_VISIBLE_PX - w), Math.max(KEEP_VISIBLE_PX - w, size.w - KEEP_VISIBLE_PX)),
    y: Math.min(Math.max(view.y, KEEP_VISIBLE_PX - h), Math.max(KEEP_VISIBLE_PX - h, size.h - KEEP_VISIBLE_PX)),
  };
}

interface Prefs {
  grid: boolean;
  snap: boolean;
}

function loadPrefs(): Prefs {
  try {
    const stored = JSON.parse(localStorage.getItem(PREFS_KEY) ?? "{}") as Partial<Prefs> | null;
    return { grid: stored?.grid === true, snap: stored?.snap !== false };
  } catch {
    return { grid: false, snap: true };
  }
}

function savePrefs(prefs: Prefs): void {
  try {
    localStorage.setItem(PREFS_KEY, JSON.stringify(prefs));
  } catch {
    // Not persisted; applies for this session.
  }
}

/** Elements the canvas may move or resize. */
function editable(state: DesignerState): TemplateElement[] {
  const ids = new Set(state.selection);
  return state.template.elements.filter((e) => ids.has(e.id) && e.locked !== true && e.hidden !== true);
}

function rotated(rotation: number, turns: number): Rotation {
  return ((((rotation + turns * 90) % 360) + 360) % 360) as Rotation;
}

const numberFormat = new Intl.NumberFormat(lang, { minimumFractionDigits: 1, maximumFractionDigits: 1 });

export function DesignerCanvas({ ref }: { ref?: Ref<CanvasHandle> }) {
  const { state, dispatch } = useDesigner();
  const { template, zoom } = state;
  const pageWidth = template.page.widthMm;
  const pageHeight = displayHeight(template);
  const continuous = template.page.heightMm === null;

  const viewport = useRef<HTMLDivElement>(null);
  const pageRoot = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState<Size>({ w: 0, h: 0 });
  const [view, setView] = useState<View>({ zoom, x: 0, y: 0 });
  const [ready, setReady] = useState(false);
  /** The page stays fitted while the viewport resizes until the user pans or zooms. */
  const autoFit = useRef(true);
  const [prefs, setPrefs] = useState(loadPrefs);
  const [cursor, setCursor] = useState<Point | null>(null);
  const [hover, setHover] = useState<string | null>(null);
  const [drag, setDrag] = useState<Point | null>(null);
  const [guides, setGuides] = useState<Guide[]>([]);
  const [marquee, setMarquee] = useState<Box | null>(null);
  const [readout, setReadout] = useState<string | null>(null);
  const [panning, setPanning] = useState<"ready" | "active" | null>(null);
  const [menu, setMenu] = useState<Point | null>(null);

  // The store's zoom changed elsewhere: keep the viewport centre in place.
  let shown = view;
  if (view.zoom !== zoom) {
    const scale = zoom / view.zoom;
    shown = clampView(
      { zoom, x: size.w / 2 - (size.w / 2 - view.x) * scale, y: size.h / 2 - (size.h / 2 - view.y) * scale },
      size,
      pageWidth,
      pageHeight,
    );
    setView(shown);
  }

  const gesture = useRef<Gesture | null>(null);
  const space = useRef(false);
  const nudging = useRef(false);
  /** Latest render values for handlers that run outside React (wheel, gestures, imperative handle). */
  const latest = useRef({ state, dispatch, view: shown, size, pageHeight, prefs });
  useLayoutEffect(() => {
    latest.current = { state, dispatch, view: shown, size, pageHeight, prefs };
  });

  // -------------------------------------------------------------------------
  // View

  /** Applies a view now (several wheel events can arrive before a render). */
  const applyView = (next: View): void => {
    const current = latest.current;
    const clamped = clampView(
      { ...next, zoom: clampZoom(next.zoom) },
      current.size,
      current.state.template.page.widthMm,
      current.pageHeight,
    );
    current.view = clamped;
    setView(clamped);
    if (clamped.zoom !== current.state.zoom) current.dispatch({ type: "setZoom", zoom: clamped.zoom });
  };

  /** Zooms keeping the page point under (`px`, `py`) (viewport px) in place. */
  const zoomAt = (target: number, px: number, py: number): void => {
    autoFit.current = false;
    const current = latest.current.view;
    const next = clampZoom(target);
    const scale = next / current.zoom;
    applyView({ zoom: next, x: px - (px - current.x) * scale, y: py - (py - current.y) * scale });
  };

  const zoomCentered = (target: number): void => {
    const { size: current } = latest.current;
    zoomAt(target, current.w / 2, current.h / 2);
  };

  const fit = (): void => {
    autoFit.current = true;
    const current = latest.current;
    const { w, h } = current.size;
    if (w <= 0 || h <= 0) return;
    const page = current.state.template.page;
    const fitHeight = page.heightMm ?? Math.min(current.pageHeight, page.widthMm * 1.4);
    const next = clampZoom(Math.min((w - 2 * FIT_MARGIN_PX) / page.widthMm, (h - 2 * FIT_MARGIN_PX) / fitHeight));
    applyView({
      zoom: next,
      x: (w - page.widthMm * next) / 2,
      y: page.heightMm === null ? FIT_MARGIN_PX : (h - page.heightMm * next) / 2,
    });
    setReady(true);
  };

  const viewportRect = (): DOMRect => viewport.current?.getBoundingClientRect() ?? new DOMRect();

  const toMm = (clientX: number, clientY: number): Point => {
    const rect = viewportRect();
    const current = latest.current.view;
    return { x: (clientX - rect.left - current.x) / current.zoom, y: (clientY - rect.top - current.y) / current.zoom };
  };

  useImperativeHandle(ref, () => ({
    fit,
    centerMm: () => {
      const { size: current, view: v } = latest.current;
      return { xMm: round((current.w / 2 - v.x) / v.zoom), yMm: round((current.h / 2 - v.y) / v.zoom) };
    },
    focus: () => {
      viewport.current?.focus({ preventScroll: true });
    },
  }));

  // Viewport size.
  useLayoutEffect(() => {
    const element = viewport.current;
    if (!element) return;
    const observer = new ResizeObserver(([entry]) => {
      if (entry) setSize({ w: entry.contentRect.width, h: entry.contentRect.height });
    });
    observer.observe(element);
    return () => {
      observer.disconnect();
    };
  }, []);

  // Fit when first shown, when another template is loaded and when the page size changes.
  const loaded = state.past.length === 0 && state.future.length === 0 ? template : null;
  const fitted = useRef<{ page: string; template: PrintTemplate | null } | null>(null);
  const measured = size.w > 0 && size.h > 0;
  useLayoutEffect(() => {
    if (!measured) return;
    const page = `${String(pageWidth)}x${String(template.page.heightMm)}`;
    const previous = fitted.current;
    if (previous !== null && previous.page === page && (loaded === null || loaded === previous.template)) return;
    fitted.current = { page, template: loaded ?? previous?.template ?? null };
    fit();
    // `fit` reads everything else through `latest`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [measured, pageWidth, template.page.heightMm, loaded]);

  // The viewport can be measured before it reaches its final size (first open
  // of the designer): keep the page fitted as the size settles.
  useEffect(() => {
    if (!measured || !autoFit.current) return;
    fit();
    // `fit` reads everything else through `latest`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [size.w, size.h]);

  // Wheel: pan; with Ctrl/⌘ (and trackpad pinch) zoom around the pointer. Safari pinch arrives as gesture events.
  useEffect(() => {
    const element = viewport.current;
    if (!element) return;
    let pinchBase: number | null = null;
    const onWheel = (event: WheelEvent): void => {
      event.preventDefault();
      if (gesture.current !== null) return;
      const rect = element.getBoundingClientRect();
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? rect.height : 1;
      let dx = event.deltaX * unit;
      let dy = event.deltaY * unit;
      if (event.ctrlKey || event.metaKey) {
        if (pinchBase !== null) return;
        // One mouse notch (deltaY 100) is about 13 %; trackpad pinch deltas are a few units.
        const factor = Math.exp(-Math.max(-30, Math.min(30, dy)) * 0.004);
        zoomAt(latest.current.view.zoom * factor, event.clientX - rect.left, event.clientY - rect.top);
        return;
      }
      if (event.shiftKey && dx === 0) {
        dx = dy;
        dy = 0;
      }
      autoFit.current = false;
      const current = latest.current.view;
      applyView({ ...current, x: current.x - dx, y: current.y - dy });
    };
    const onGestureStart = (event: Event): void => {
      event.preventDefault();
      pinchBase = latest.current.view.zoom;
    };
    const onGestureChange = (event: Event): void => {
      event.preventDefault();
      const pinch = event as Event & { scale: number; clientX: number; clientY: number };
      if (pinchBase === null) return;
      const rect = element.getBoundingClientRect();
      zoomAt(pinchBase * pinch.scale, pinch.clientX - rect.left, pinch.clientY - rect.top);
    };
    const onGestureEnd = (event: Event): void => {
      event.preventDefault();
      pinchBase = null;
    };
    element.addEventListener("wheel", onWheel, { passive: false });
    element.addEventListener("gesturestart", onGestureStart);
    element.addEventListener("gesturechange", onGestureChange);
    element.addEventListener("gestureend", onGestureEnd);
    return () => {
      element.removeEventListener("wheel", onWheel);
      element.removeEventListener("gesturestart", onGestureStart);
      element.removeEventListener("gesturechange", onGestureChange);
      element.removeEventListener("gestureend", onGestureEnd);
    };
    // The handlers read the view through `latest`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const updatePrefs = (patch: Partial<Prefs>): void => {
    const next = { ...prefs, ...patch };
    setPrefs(next);
    savePrefs(next);
  };

  // -------------------------------------------------------------------------
  // Selection geometry

  const selected = new Set(state.selection);
  const selectedList = template.elements.filter((e) => selected.has(e.id));
  const editableList = editable(state);
  const group = unionBox(editableList.map(footprint));
  const grid = gridStep(shown.zoom);

  // -------------------------------------------------------------------------
  // Pointer

  const startMove = (event: PointerEvent, ids: string[], clickSelect: string | null): void => {
    const idSet = new Set(ids);
    const elements = template.elements.filter((e) => idSet.has(e.id) && e.locked !== true && e.hidden !== true);
    const box = unionBox(elements.map(footprint));
    if (box === null) return;
    gesture.current = {
      kind: "move",
      start: toMm(event.clientX, event.clientY),
      ids: elements.map((e) => e.id),
      group: box,
      targets: snapTargets(template.elements, idSet, pageWidth, pageHeight),
      moved: false,
      clickSelect,
      dx: 0,
      dy: 0,
    };
  };

  const onPointerDown = (event: PointerEvent<HTMLDivElement>): void => {
    const element = event.currentTarget;
    element.focus({ preventScroll: true });
    if (gesture.current !== null) return;
    if (event.button === 1 || (event.button === 0 && space.current)) {
      event.preventDefault();
      element.setPointerCapture(event.pointerId);
      gesture.current = { kind: "pan", startX: event.clientX, startY: event.clientY, view: shown };
      setPanning("active");
      return;
    }
    const point = toMm(event.clientX, event.clientY);
    const hit = hitTest(template.elements, point.x, point.y, HIT_PX / shown.zoom);
    if (event.button === 2) {
      if (hit && !selected.has(hit.id)) dispatch({ type: "select", ids: [hit.id] });
      else if (!hit && !(group && containsPoint(group, point.x, point.y, 0))) dispatch({ type: "select", ids: [] });
      return;
    }
    if (event.button !== 0) return;
    element.setPointerCapture(event.pointerId);
    setHover(null);
    if (hit) {
      if (event.shiftKey) {
        dispatch({ type: "select", ids: [hit.id], additive: true });
        if (selected.has(hit.id)) return;
        startMove(event, [...state.selection, hit.id], null);
      } else if (selected.has(hit.id)) {
        startMove(event, state.selection, state.selection.length > 1 ? hit.id : null);
      } else {
        dispatch({ type: "select", ids: [hit.id] });
        startMove(event, [hit.id], null);
      }
      return;
    }
    if (!event.shiftKey && editableList.length > 1 && group && containsPoint(group, point.x, point.y, 0)) {
      startMove(event, state.selection, null);
      return;
    }
    const base = event.shiftKey ? state.selection : [];
    if (!event.shiftKey && state.selection.length > 0) dispatch({ type: "select", ids: [] });
    gesture.current = { kind: "marquee", start: point, base, last: base.join("\n") };
  };

  const startResize = (event: PointerEvent, handle: Handle): void => {
    event.stopPropagation();
    // Keeps focus (and so the shortcuts) on the canvas instead of the handle.
    event.preventDefault();
    if (event.button !== 0 || group === null) return;
    viewport.current?.focus({ preventScroll: true });
    viewport.current?.setPointerCapture(event.pointerId);
    const ids = new Set(editableList.map((e) => e.id));
    gesture.current = {
      kind: "resize",
      start: toMm(event.clientX, event.clientY),
      handle,
      group,
      items: editableList.map((element) => ({ element, box: footprint(element) })),
      targets: snapTargets(template.elements, ids, pageWidth, pageHeight),
      begun: false,
    };
  };

  const startRotate = (event: PointerEvent): void => {
    event.stopPropagation();
    event.preventDefault();
    if (event.button !== 0 || group === null) return;
    viewport.current?.focus({ preventScroll: true });
    viewport.current?.setPointerCapture(event.pointerId);
    const rect = viewportRect();
    const center = {
      x: rect.left + shown.x + (group.x + group.w / 2) * shown.zoom,
      y: rect.top + shown.y + (group.y + group.h / 2) * shown.zoom,
    };
    gesture.current = {
      kind: "rotate",
      center,
      startAngle: Math.atan2(event.clientY - center.y, event.clientX - center.x),
      items: editableList.map((e) => ({ id: e.id, rotation: e.rotation ?? 0 })),
      turns: 0,
      begun: false,
    };
  };

  const onPointerMove = (event: PointerEvent<HTMLDivElement>): void => {
    const point = toMm(event.clientX, event.clientY);
    setCursor(point);
    const current = gesture.current;
    if (current === null) {
      if (menu !== null) return;
      const hit = hitTest(template.elements, point.x, point.y, HIT_PX / shown.zoom);
      const id = hit && !selected.has(hit.id) ? hit.id : null;
      if (id !== hover) setHover(id);
      return;
    }
    const threshold = SNAP_PX / shown.zoom;
    const snapGrid = prefs.grid ? grid : null;
    switch (current.kind) {
      case "pan":
        autoFit.current = false;
        applyView({
          ...current.view,
          zoom: shown.zoom,
          x: current.view.x + event.clientX - current.startX,
          y: current.view.y + event.clientY - current.startY,
        });
        return;
      case "marquee": {
        const box: Box = {
          x: Math.min(current.start.x, point.x),
          y: Math.min(current.start.y, point.y),
          w: Math.abs(point.x - current.start.x),
          h: Math.abs(point.y - current.start.y),
        };
        setMarquee(box);
        const ids = new Set(current.base);
        for (const element of template.elements) {
          if (element.locked !== true && element.hidden !== true && intersects(footprint(element), box)) ids.add(element.id);
        }
        const key = [...ids].join("\n");
        if (key !== current.last) {
          current.last = key;
          dispatch({ type: "select", ids: [...ids] });
        }
        return;
      }
      case "move": {
        let dx = point.x - current.start.x;
        let dy = point.y - current.start.y;
        if (!current.moved) {
          if (Math.hypot(dx, dy) * shown.zoom < DRAG_PX) return;
          current.moved = true;
        }
        const { group: start, targets } = current;
        let moved: Box = { ...start, x: start.x + dx, y: start.y + dy };
        let found: Guide[] = [];
        if (prefs.snap && !event.altKey) {
          dx += snapOffset([moved.x, moved.x + moved.w / 2, moved.x + moved.w], targets.x, threshold, snapGrid);
          dy += snapOffset([moved.y, moved.y + moved.h / 2, moved.y + moved.h], targets.y, threshold, snapGrid);
          moved = { ...start, x: start.x + dx, y: start.y + dy };
          found = guidesFor(moved, targets);
        }
        if (found.length === 0 && snapGrid === null) {
          dx = round(dx);
          dy = round(dy);
        }
        current.dx = dx;
        current.dy = dy;
        previewTranslate(pageRoot.current, current.ids, `${String(dx)}mm ${String(dy)}mm`);
        setDrag({ x: dx, y: dy });
        setGuides(found);
        setReadout(`X ${numberFormat.format(start.x + dx)}  Y ${numberFormat.format(start.y + dy)}`);
        return;
      }
      case "resize": {
        const snap = prefs.snap && !event.altKey;
        const { targets } = current;
        const next = resizeBox({
          start: current.group,
          handle: current.handle,
          dx: point.x - current.start.x,
          dy: point.y - current.start.y,
          keepAspect: event.shiftKey,
          snapX: (edge) => (snap ? edge + snapOffset([edge], targets.x, threshold, snapGrid) : round(edge)),
          snapY: (edge) => (snap ? edge + snapOffset([edge], targets.y, threshold, snapGrid) : round(edge)),
        });
        const changes: Record<string, ElementPatch> = {};
        for (const { element, box } of current.items) {
          changes[element.id] = boxFields(element, mapBox(box, current.group, next));
        }
        if (!current.begun) {
          current.begun = true;
          dispatch({ type: "beginGesture" });
        }
        dispatch({ type: "updateEach", changes });
        setGuides(snap ? guidesFor(next, targets) : []);
        setReadout(`${numberFormat.format(next.w)} × ${numberFormat.format(next.h)}`);
        return;
      }
      case "rotate": {
        const angle = Math.atan2(event.clientY - current.center.y, event.clientX - current.center.x);
        const turns = Math.round((angle - current.startAngle) / (Math.PI / 2));
        if (turns === current.turns) return;
        current.turns = turns;
        if (!current.begun) {
          current.begun = true;
          dispatch({ type: "beginGesture" });
        }
        dispatch({ type: "updateEach", changes: rotations(current.items, turns) });
        setReadout(`${String(rotated(current.items[0]?.rotation ?? 0, turns))}°`);
        return;
      }
    }
  };

  const finishGesture = (commit: boolean): void => {
    const current = gesture.current;
    gesture.current = null;
    if (current === null) return;
    switch (current.kind) {
      case "pan":
        setPanning(space.current ? "ready" : null);
        break;
      case "marquee":
        setMarquee(null);
        break;
      case "move":
        if (current.moved && commit) {
          const changes: Record<string, ElementPatch> = {};
          for (const element of template.elements) {
            if (current.ids.includes(element.id)) {
              changes[element.id] = { xMm: round(element.xMm + current.dx), yMm: round(element.yMm + current.dy) };
            }
          }
          flushSync(() => {
            dispatch({ type: "updateEach", changes });
            setDrag(null);
          });
        } else if (!current.moved && current.clickSelect !== null) {
          dispatch({ type: "select", ids: [current.clickSelect] });
        }
        previewTranslate(pageRoot.current, current.ids, "");
        setDrag(null);
        break;
      case "resize":
        if (current.begun) dispatch({ type: "endGesture" });
        break;
      case "rotate":
        if (current.begun) dispatch({ type: "endGesture" });
        // A click on the handle turns a quarter clockwise.
        else if (commit) dispatch({ type: "updateEach", changes: rotations(current.items, 1) });
        break;
    }
    setGuides([]);
    setReadout(null);
  };

  // -------------------------------------------------------------------------
  // Commands

  const rotateSelection = (turns: number): void => {
    const items = editableList.map((e) => ({ id: e.id, rotation: e.rotation ?? 0 }));
    if (items.length > 0) dispatch({ type: "updateEach", changes: rotations(items, turns) });
  };

  const setFlag = (flag: "locked" | "hidden"): void => {
    const ids = editableList.map((e) => e.id);
    if (ids.length === 0) return;
    dispatch({ type: "update", ids, patch: { [flag]: true } });
    dispatch({ type: "select", ids: [] });
  };

  const endNudge = (): void => {
    if (!nudging.current) return;
    nudging.current = false;
    dispatch({ type: "endGesture" });
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>): void => {
    const mod = event.metaKey || event.ctrlKey;
    const { code } = event;
    if (code === "Space" && !mod) {
      if (!space.current) {
        space.current = true;
        if (gesture.current === null) setPanning("ready");
      }
    } else if (code === "Escape") {
      dispatch({ type: "select", ids: [] });
    } else if ((code === "Delete" || code === "Backspace") && !mod) {
      deleteSelection(state, dispatch);
    } else if (code.startsWith("Arrow") && !mod) {
      if (editableList.length === 0) return;
      const step = event.shiftKey ? 1 : 0.1;
      const dx = code === "ArrowLeft" ? -step : code === "ArrowRight" ? step : 0;
      const dy = code === "ArrowUp" ? -step : code === "ArrowDown" ? step : 0;
      if (!nudging.current) {
        nudging.current = true;
        dispatch({ type: "beginGesture" });
      }
      const changes: Record<string, ElementPatch> = {};
      for (const element of editableList) {
        changes[element.id] = { xMm: round(element.xMm + dx), yMm: round(element.yMm + dy) };
      }
      dispatch({ type: "updateEach", changes });
    } else if (code === "KeyR" && !mod && !event.altKey) {
      rotateSelection(event.shiftKey ? -1 : 1);
    } else if (mod && !event.altKey) {
      switch (code) {
        case "KeyA":
          dispatch({ type: "selectAll" });
          break;
        case "KeyC":
          copySelection(state);
          break;
        case "KeyX":
          cutSelection(state, dispatch);
          break;
        case "KeyV":
          pasteClipboard(state, dispatch);
          break;
        case "KeyD":
          duplicateSelection(state, dispatch);
          break;
        case "KeyZ":
          endNudge();
          dispatch({ type: event.shiftKey ? "redo" : "undo" });
          break;
        case "KeyY":
          endNudge();
          dispatch({ type: "redo" });
          break;
        case "Digit0":
          fit();
          break;
        case "Digit1":
          zoomCentered(PX_PER_MM);
          break;
        case "Equal":
        case "NumpadAdd":
          zoomCentered(shown.zoom * ZOOM_STEP);
          break;
        case "Minus":
        case "NumpadSubtract":
          zoomCentered(shown.zoom / ZOOM_STEP);
          break;
        default:
          return;
      }
    } else {
      return;
    }
    event.preventDefault();
  };

  const onKeyUp = (event: KeyboardEvent<HTMLDivElement>): void => {
    if (event.code === "Space") {
      space.current = false;
      if (gesture.current?.kind !== "pan") setPanning(null);
    } else if (event.code.startsWith("Arrow")) {
      endNudge();
    }
  };

  const menuEntries = (): MenuEntry[] => {
    const any = selectedList.length > 0;
    const edit = editableList.length > 0;
    return [
      { label: t("canvasCut"), shortcut: `${MOD}X`, disabled: !edit, run: () => { cutSelection(state, dispatch); } },
      { label: t("canvasCopy"), shortcut: `${MOD}C`, disabled: !any, run: () => { copySelection(state); } },
      { label: t("canvasPaste"), shortcut: `${MOD}V`, disabled: !hasClipboard(), run: () => { pasteClipboard(state, dispatch); } },
      { label: t("canvasDuplicate"), shortcut: `${MOD}D`, disabled: !any, run: () => { duplicateSelection(state, dispatch); } },
      null,
      { label: t("canvasBringToFront"), disabled: !any, run: () => { dispatch({ type: "reorder", ids: state.selection, to: "front" }); } },
      { label: t("canvasSendToBack"), disabled: !any, run: () => { dispatch({ type: "reorder", ids: state.selection, to: "back" }); } },
      null,
      { label: t("canvasRotate"), shortcut: "R", disabled: !edit, run: () => { rotateSelection(1); } },
      { label: t("canvasLock"), disabled: !edit, run: () => { setFlag("locked"); } },
      { label: t("canvasHide"), disabled: !edit, run: () => { setFlag("hidden"); } },
      null,
      { label: t("canvasDelete"), shortcut: IS_MAC ? "⌫" : "Del", danger: true, disabled: !edit, run: () => { deleteSelection(state, dispatch); } },
    ];
  };

  // -------------------------------------------------------------------------
  // Render

  const data = state.showData ? sampleRecord(state.sample) : undefined;
  const hovered = hover === null || drag !== null ? undefined : template.elements.find((e) => e.id === hover);
  const toScreen = (box: Box, dx = 0, dy = 0): CSSProperties => ({
    left: shown.x + (box.x + dx) * shown.zoom,
    top: shown.y + (box.y + dy) * shown.zoom,
    width: box.w * shown.zoom,
    height: box.h * shown.zoom,
  });
  const range = (axis: "x" | "y"): readonly [number, number] | null => {
    if (group === null) return null;
    const start = axis === "x" ? group.x + (drag?.x ?? 0) : group.y + (drag?.y ?? 0);
    return [start, start + (axis === "x" ? group.w : group.h)];
  };

  return (
    <div className="relative flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-canvas select-none">
      <div className="flex shrink-0" style={{ height: RULER_SIZE }}>
        <div
          className="shrink-0 border-r border-b border-line-strong bg-surface-2"
          style={{ width: RULER_SIZE, height: RULER_SIZE }}
          aria-hidden
        />
        <div className="min-w-0 flex-1 overflow-hidden">
          <Ruler
            axis="x"
            length={size.w}
            origin={shown.x}
            zoom={shown.zoom}
            pageMm={pageWidth}
            cursor={cursor?.x ?? null}
            range={range("x")}
          />
        </div>
      </div>
      <div className="flex min-h-0 flex-1">
        <div className="shrink-0 overflow-hidden" style={{ width: RULER_SIZE }}>
          <Ruler
            axis="y"
            length={size.h}
            origin={shown.y}
            zoom={shown.zoom}
            pageMm={pageHeight}
            cursor={cursor?.y ?? null}
            range={range("y")}
          />
        </div>
        <div
          ref={viewport}
          role="application"
          aria-label={t("canvasLabel")}
          aria-roledescription={t("canvasLabel")}
          tabIndex={0}
          onMouseDown={(event) => {
            // Middle-drag pans; without this the browser starts its autoscroll mode.
            if (event.button === 1) event.preventDefault();
          }}
          onPointerDown={onPointerDown}
          onPointerMove={onPointerMove}
          onPointerUp={() => {
            finishGesture(true);
          }}
          onPointerCancel={() => {
            finishGesture(false);
          }}
          onLostPointerCapture={() => {
            finishGesture(true);
          }}
          onPointerLeave={() => {
            if (gesture.current === null) {
              setCursor(null);
              setHover(null);
            }
          }}
          onKeyDown={onKeyDown}
          onKeyUp={onKeyUp}
          onBlur={() => {
            space.current = false;
            setPanning(null);
            endNudge();
          }}
          onContextMenu={(event) => {
            event.preventDefault();
            if (gesture.current === null) setMenu({ x: event.clientX, y: event.clientY });
          }}
          onDragOver={(event) => {
            if (!event.dataTransfer.types.includes(PALETTE_MIME)) return;
            event.preventDefault();
            event.dataTransfer.dropEffect = "copy";
          }}
          onDrop={(event) => {
            const item = event.dataTransfer.getData(PALETTE_MIME);
            if (!isPaletteItem(item)) return;
            event.preventDefault();
            const point = toMm(event.clientX, event.clientY);
            dispatch({ type: "add", element: paletteElement(template, item, point.x, point.y) });
            event.currentTarget.focus({ preventScroll: true });
          }}
          className="relative min-w-0 flex-1 touch-none overflow-hidden outline-none"
          style={{ cursor: panning === "active" ? "grabbing" : panning === "ready" ? "grab" : "default" }}
        >
          <div
            className="pointer-events-none absolute top-0 left-0 origin-top-left shadow-[0_1px_2px_rgb(16_24_40/0.08),0_8px_28px_-6px_rgb(16_24_40/0.22)] dark:shadow-[0_0_0_1px_rgb(255_255_255/0.08),0_12px_36px_rgb(0_0_0/0.6)]"
            style={{
              transform: `translate(${String(shown.x)}px, ${String(shown.y)}px)`,
              width: pageWidth * shown.zoom,
              height: pageHeight * shown.zoom,
              visibility: ready ? "visible" : "hidden",
              maskImage: continuous ? "linear-gradient(to bottom, #000 calc(100% - 56px), transparent)" : undefined,
            }}
          >
            <div
              ref={pageRoot}
              style={{ transform: `scale(${String(shown.zoom / PX_PER_MM)})`, transformOrigin: "0 0" }}
            >
              <PageView template={template} heightMm={pageHeight} data={data} />
            </div>
          </div>

          {ready && prefs.grid && <GridOverlay view={shown} widthMm={pageWidth} heightMm={pageHeight} step={grid} />}

          {ready && continuous && (
            <div
              className="pointer-events-none absolute flex -translate-x-1/2 items-center gap-1.5 rounded-full border border-line bg-surface px-2.5 py-1 text-xs whitespace-nowrap text-fg-muted elevation-card"
              style={{ left: shown.x + (pageWidth * shown.zoom) / 2, top: shown.y + pageHeight * shown.zoom + 10 }}
            >
              <ScrollText className="size-3.5" strokeWidth={1.9} aria-hidden />
              {t("canvasRoll")}
            </div>
          )}

          {hovered && (
            <div
              className="pointer-events-none absolute border border-accent/70"
              style={toScreen(footprint(hovered))}
              aria-hidden
            />
          )}

          <SelectionLayer
            view={shown}
            boxes={selectedList.map((e) => ({ id: e.id, box: footprint(e), locked: e.locked === true || e.hidden === true }))}
            group={group}
            drag={drag}
            showHandles={drag === null && readout === null}
            onHandleDown={startResize}
            onRotateDown={startRotate}
          />

          {guides.map((guide, index) => (
            <div
              key={index}
              className="pointer-events-none absolute bg-[#f2385a]"
              style={
                guide.axis === "x"
                  ? {
                      left: Math.round(shown.x + guide.pos * shown.zoom),
                      top: shown.y + guide.from * shown.zoom - 6,
                      width: 1,
                      height: (guide.to - guide.from) * shown.zoom + 12,
                    }
                  : {
                      top: Math.round(shown.y + guide.pos * shown.zoom),
                      left: shown.x + guide.from * shown.zoom - 6,
                      height: 1,
                      width: (guide.to - guide.from) * shown.zoom + 12,
                    }
              }
              aria-hidden
            />
          ))}

          {marquee && (
            <div
              className="pointer-events-none absolute border border-accent bg-accent/10"
              style={toScreen(marquee)}
              aria-hidden
            />
          )}

          {readout !== null && group !== null && (
            <div
              className="pointer-events-none absolute -translate-x-1/2 rounded-md bg-accent px-1.5 py-0.5 text-[11px] font-medium whitespace-pre text-accent-fg tabular-nums elevation-raised"
              style={{
                left: shown.x + (group.x + (drag?.x ?? 0) + group.w / 2) * shown.zoom,
                top: shown.y + (group.y + (drag?.y ?? 0) + group.h) * shown.zoom + 8,
              }}
            >
              {readout}
            </div>
          )}
        </div>
      </div>

      <ViewBar
        zoomPercent={Math.round((shown.zoom / PX_PER_MM) * 100)}
        grid={prefs.grid}
        snap={prefs.snap}
        onGrid={() => {
          updatePrefs({ grid: !prefs.grid });
        }}
        onSnap={() => {
          updatePrefs({ snap: !prefs.snap });
        }}
        onZoomIn={() => {
          zoomCentered(shown.zoom * ZOOM_STEP);
        }}
        onZoomOut={() => {
          zoomCentered(shown.zoom / ZOOM_STEP);
        }}
        onActualSize={() => {
          zoomCentered(PX_PER_MM);
        }}
        onFit={fit}
      />

      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          label={t("canvasLabel")}
          entries={menuEntries()}
          onClose={() => {
            setMenu(null);
            viewport.current?.focus({ preventScroll: true });
          }}
        />
      )}
    </div>
  );
}

/** Drag preview: shifts the rendered elements with CSS `translate` (composes with their rotation). */
function previewTranslate(root: HTMLElement | null, ids: readonly string[], translate: string): void {
  if (root === null) return;
  const wanted = new Set(ids);
  for (const node of root.querySelectorAll<HTMLElement>("[data-element-id]")) {
    if (wanted.has(node.dataset.elementId ?? "")) node.style.translate = translate;
  }
}

function rotations(items: readonly { id: string; rotation: Rotation }[], turns: number): Record<string, ElementPatch> {
  const changes: Record<string, ElementPatch> = {};
  for (const { id, rotation } of items) changes[id] = { rotation: rotated(rotation, turns) };
  return changes;
}

// ---------------------------------------------------------------------------
// Overlays

function GridOverlay({ view, widthMm, heightMm, step }: { view: View; widthMm: number; heightMm: number; step: number }) {
  const minor = step * view.zoom;
  const major = 10 * view.zoom;
  const layers = [
    "linear-gradient(to right, rgb(62 95 216 / 0.22) 1px, transparent 1px)",
    "linear-gradient(to bottom, rgb(62 95 216 / 0.22) 1px, transparent 1px)",
  ];
  const sizes = [`${String(major)}px ${String(major)}px`, `${String(major)}px ${String(major)}px`];
  if (step < 10) {
    layers.push(
      "linear-gradient(to right, rgb(62 95 216 / 0.1) 1px, transparent 1px)",
      "linear-gradient(to bottom, rgb(62 95 216 / 0.1) 1px, transparent 1px)",
    );
    sizes.push(`${String(minor)}px ${String(minor)}px`, `${String(minor)}px ${String(minor)}px`);
  }
  return (
    <div
      className="pointer-events-none absolute"
      style={{
        left: view.x,
        top: view.y,
        width: widthMm * view.zoom,
        height: heightMm * view.zoom,
        backgroundImage: layers.join(","),
        backgroundSize: sizes.join(","),
      }}
      aria-hidden
    />
  );
}

function SelectionLayer({
  view,
  boxes,
  group,
  drag,
  showHandles,
  onHandleDown,
  onRotateDown,
}: {
  view: View;
  boxes: readonly { id: string; box: Box; locked: boolean }[];
  group: Box | null;
  drag: Point | null;
  showHandles: boolean;
  onHandleDown: (event: PointerEvent, handle: Handle) => void;
  onRotateDown: (event: PointerEvent) => void;
}) {
  const dx = drag?.x ?? 0;
  const dy = drag?.y ?? 0;
  const place = (box: Box, moves: boolean): CSSProperties => ({
    left: view.x + (box.x + (moves ? dx : 0)) * view.zoom,
    top: view.y + (box.y + (moves ? dy : 0)) * view.zoom,
    width: box.w * view.zoom,
    height: box.h * view.zoom,
  });
  const single = boxes.length === 1;
  const groupStyle = group ? place(group, true) : null;
  const groupWidth = group ? group.w * view.zoom : 0;
  const groupHeight = group ? group.h * view.zoom : 0;
  return (
    <>
      {boxes.map(({ id, box, locked }) =>
        single && !locked ? null : (
          <div
            key={id}
            className={`pointer-events-none absolute border ${locked ? "border-dashed border-fg-subtle" : "border-accent/80"}`}
            style={place(box, !locked)}
            aria-hidden
          />
        ),
      )}
      {group && groupStyle && (
        <div className="pointer-events-none absolute border border-accent" style={groupStyle}>
          {showHandles && (
            <>
              <div
                className="absolute left-1/2 h-4 w-px -translate-x-1/2 bg-accent"
                style={{ top: -16 }}
                aria-hidden
              />
              <button
                type="button"
                tabIndex={-1}
                title={t("canvasRotate")}
                aria-label={t("canvasRotate")}
                onPointerDown={onRotateDown}
                className="pointer-events-auto absolute left-1/2 flex size-5 -translate-x-1/2 cursor-grab items-center justify-center rounded-full border border-accent bg-white text-accent shadow-sm"
                style={{ top: -34 }}
              >
                <RotateCw className="size-3" strokeWidth={2.4} aria-hidden />
              </button>
              {HANDLES.map((handle) => {
                const [ax, ay] = HANDLE_ANCHORS[handle];
                // Edge handles crowd small boxes; corners always show.
                if ((ax === 0.5 && groupWidth < 28) || (ay === 0.5 && groupHeight < 28)) return null;
                return (
                  <div
                    key={handle}
                    onPointerDown={(event) => {
                      onHandleDown(event, handle);
                    }}
                    className="pointer-events-auto absolute size-2 -translate-1/2 rounded-[2px] border border-accent bg-white shadow-sm"
                    style={{ left: `${String(ax * 100)}%`, top: `${String(ay * 100)}%`, cursor: HANDLE_CURSORS[handle] }}
                  />
                );
              })}
            </>
          )}
        </div>
      )}
    </>
  );
}
