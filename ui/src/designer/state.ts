// Designer state: the edited template, selection, view and undo history.
// One reducer owns every change so undo/redo, dirty tracking and autosave
// see all of them. Pointer gestures (drag, resize, rotate) bracket their
// updates with `beginGesture`/`endGesture` so one gesture is one undo step.

import { createContext, useContext, type Dispatch } from "react";

import type {
  ElementType,
  PrintTemplate,
  TemplateElement,
  TemplatePage,
} from "../api";

/** Undo depth. */
const MAX_HISTORY = 200;

/** Zoom limits, in screen pixels per millimetre. */
export const MIN_ZOOM = 0.5;
export const MAX_ZOOM = 40;

/** Optional fields where `undefined` removes the field (back to its default). */
export type Removable<T> = { [K in keyof T]?: T[K] | undefined };

/**
 * A partial update of any element kind (fields of other kinds are ignored by
 * the renderer); `undefined` removes a field.
 */
export type ElementPatch = Removable<Omit<TemplateElement, "type" | "id">> & Record<string, unknown>;

/** `{ ...value, ...patch }` without the fields `patch` sets to `undefined`. */
export function withPatch<T extends object>(value: T, patch: Removable<T>): T {
  const merged: Record<string, unknown> = { ...value, ...patch };
  return Object.fromEntries(Object.entries(merged).filter(([, field]) => field !== undefined)) as T;
}

export interface DesignerState {
  template: PrintTemplate;
  /** Selected element ids, in selection order. */
  selection: string[];
  /** Screen pixels per millimetre. */
  zoom: number;
  /** Sample data JSON as typed; `sample` is its last valid parse. */
  sampleText: string;
  sample: unknown;
  /** `sampleText` does not parse. */
  sampleError: boolean;
  /** The canvas shows text bound to `sample` instead of the placeholders. */
  showData: boolean;
  past: PrintTemplate[];
  future: PrintTemplate[];
  /** A gesture is in progress; its first update already saved history. */
  gesture: boolean;
  gestureSaved: boolean;
  /** Changed since `load` or the last `markSaved`. */
  dirty: boolean;
}

export type DesignerAction =
  | { type: "load"; template: PrintTemplate; sample?: unknown; sampleText?: string; dirty?: boolean }
  | { type: "setName"; name: string }
  | { type: "setPage"; page: Removable<TemplatePage> }
  | { type: "add"; element: TemplateElement }
  | { type: "update"; ids: readonly string[]; patch: ElementPatch }
  | { type: "updateEach"; changes: Readonly<Record<string, ElementPatch>> }
  | { type: "remove"; ids: readonly string[] }
  | { type: "reorder"; ids: readonly string[]; to: "front" | "back" | "forward" | "backward" }
  /** Moves one element to `index` in paint order (layers panel drag). */
  | { type: "move"; id: string; index: number }
  | { type: "paste"; elements: readonly TemplateElement[] }
  | { type: "select"; ids: readonly string[]; additive?: boolean }
  | { type: "selectAll" }
  | { type: "undo" }
  | { type: "redo" }
  | { type: "beginGesture" }
  | { type: "endGesture" }
  | { type: "setZoom"; zoom: number }
  | { type: "setSample"; text: string }
  | { type: "showData"; show: boolean }
  | { type: "markSaved" };

export function emptyTemplate(): PrintTemplate {
  return { version: 1, page: { widthMm: 100, heightMm: 150 }, elements: [] };
}

export function initialState(template: PrintTemplate = emptyTemplate(), sample: unknown = {}): DesignerState {
  return {
    template,
    selection: [],
    zoom: 4,
    sampleText: JSON.stringify(sample, null, 2),
    sample,
    sampleError: false,
    showData: false,
    past: [],
    future: [],
    gesture: false,
    gestureSaved: false,
    dirty: false,
  };
}

/** Applies a template change, recording history (once per gesture). */
function change(state: DesignerState, template: PrintTemplate): DesignerState {
  if (template === state.template) return state;
  let past = state.past;
  let gestureSaved = state.gestureSaved;
  if (!state.gesture || !state.gestureSaved) {
    past = [...state.past, state.template].slice(-MAX_HISTORY);
    gestureSaved = state.gesture;
  }
  const ids = new Set(template.elements.map((e) => e.id));
  return {
    ...state,
    template,
    past,
    future: [],
    gestureSaved,
    dirty: true,
    selection: state.selection.filter((id) => ids.has(id)),
  };
}

function patchElement(element: TemplateElement, patch: ElementPatch): TemplateElement {
  const next = withPatch<Record<string, unknown>>({ ...element }, patch);
  return { ...next, type: element.type, id: element.id } as TemplateElement;
}

function reorder(
  elements: readonly TemplateElement[],
  ids: ReadonlySet<string>,
  to: "front" | "back" | "forward" | "backward",
): TemplateElement[] {
  const moving = elements.filter((e) => ids.has(e.id));
  const rest = elements.filter((e) => !ids.has(e.id));
  if (to === "front") return [...rest, ...moving];
  if (to === "back") return [...moving, ...rest];
  const result = [...elements];
  // Swaps a selected element with an unselected neighbour on the moving side.
  const swap = (i: number, j: number): void => {
    const a = result[i];
    const b = result[j];
    if (a !== undefined && b !== undefined && ids.has(a.id) && !ids.has(b.id)) {
      result[i] = b;
      result[j] = a;
    }
  };
  if (to === "forward") {
    for (let i = result.length - 2; i >= 0; i--) swap(i, i + 1);
  } else {
    for (let i = 1; i < result.length; i++) swap(i, i - 1);
  }
  return result;
}

export function designerReducer(state: DesignerState, action: DesignerAction): DesignerState {
  const { template } = state;
  switch (action.type) {
    case "load": {
      const loaded = { ...initialState(action.template, action.sample ?? {}), zoom: state.zoom };
      if (action.dirty === true) loaded.dirty = true;
      // A draft keeps its sample text as typed, even when it does not parse.
      return action.sampleText === undefined ? loaded : designerReducer(loaded, { type: "setSample", text: action.sampleText });
    }
    case "setName": {
      const named: PrintTemplate = { ...template, name: action.name };
      if (action.name === "") delete named.name;
      return change(state, named);
    }
    case "setPage":
      return change(state, { ...template, page: withPatch(template.page, action.page) });
    case "add":
      return {
        ...change(state, { ...template, elements: [...template.elements, action.element] }),
        selection: [action.element.id],
      };
    case "paste": {
      if (action.elements.length === 0) return state;
      return {
        ...change(state, { ...template, elements: [...template.elements, ...action.elements] }),
        selection: action.elements.map((e) => e.id),
      };
    }
    case "update": {
      const ids = new Set(action.ids);
      if (ids.size === 0) return state;
      return change(state, {
        ...template,
        elements: template.elements.map((e) => (ids.has(e.id) ? patchElement(e, action.patch) : e)),
      });
    }
    case "updateEach": {
      const { changes } = action;
      if (Object.keys(changes).length === 0) return state;
      return change(state, {
        ...template,
        elements: template.elements.map((e) => {
          const patch = changes[e.id];
          return patch === undefined ? e : patchElement(e, patch);
        }),
      });
    }
    case "remove": {
      const ids = new Set(action.ids);
      if (ids.size === 0) return state;
      return change(state, { ...template, elements: template.elements.filter((e) => !ids.has(e.id)) });
    }
    case "reorder":
      return change(state, { ...template, elements: reorder(template.elements, new Set(action.ids), action.to) });
    case "move": {
      const from = template.elements.findIndex((e) => e.id === action.id);
      const moved = template.elements[from];
      const to = Math.min(Math.max(action.index, 0), template.elements.length - 1);
      if (moved === undefined || from === to) return state;
      const elements = template.elements.filter((e) => e.id !== action.id);
      elements.splice(to, 0, moved);
      return change(state, { ...template, elements });
    }
    case "select": {
      const existing = new Set(template.elements.map((e) => e.id));
      const ids = action.ids.filter((id) => existing.has(id));
      if (!action.additive) return { ...state, selection: ids };
      const selection = [...state.selection];
      for (const id of ids) {
        const index = selection.indexOf(id);
        if (index >= 0) selection.splice(index, 1);
        else selection.push(id);
      }
      return { ...state, selection };
    }
    case "selectAll":
      return { ...state, selection: template.elements.filter((e) => !e.locked).map((e) => e.id) };
    case "undo": {
      const previous = state.past.at(-1);
      if (previous === undefined) return state;
      return {
        ...state,
        template: previous,
        past: state.past.slice(0, -1),
        future: [template, ...state.future],
        dirty: true,
        selection: state.selection.filter((id) => previous.elements.some((e) => e.id === id)),
      };
    }
    case "redo": {
      const [next, ...future] = state.future;
      if (next === undefined) return state;
      return {
        ...state,
        template: next,
        past: [...state.past, template],
        future,
        dirty: true,
        selection: state.selection.filter((id) => next.elements.some((e) => e.id === id)),
      };
    }
    case "beginGesture":
      return { ...state, gesture: true, gestureSaved: false };
    case "endGesture":
      return { ...state, gesture: false, gestureSaved: false };
    case "setZoom":
      return { ...state, zoom: Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, action.zoom)) };
    case "setSample": {
      try {
        const sample: unknown = JSON.parse(action.text === "" ? "{}" : action.text);
        return { ...state, sampleText: action.text, sample, sampleError: false };
      } catch {
        return { ...state, sampleText: action.text, sampleError: true };
      }
    }
    case "showData":
      return { ...state, showData: action.show };
    case "markSaved":
      return { ...state, dirty: false };
  }
}

export const DesignerContext = createContext<{
  state: DesignerState;
  dispatch: Dispatch<DesignerAction>;
} | null>(null);

export function useDesigner(): { state: DesignerState; dispatch: Dispatch<DesignerAction> } {
  const value = useContext(DesignerContext);
  if (value === null) throw new Error("useDesigner outside DesignerContext");
  return value;
}

/** Selected elements in paint order. */
export function selectedElements(state: DesignerState): TemplateElement[] {
  const ids = new Set(state.selection);
  return state.template.elements.filter((e) => ids.has(e.id));
}

// ---------------------------------------------------------------------------
// Elements

/** Element id unique in `template`, e.g. `text-3`. */
export function createId(template: PrintTemplate, type: ElementType): string {
  const used = new Set(template.elements.map((e) => e.id));
  for (let n = 1; ; n++) {
    const id = `${type}-${String(n)}`;
    if (!used.has(id)) return id;
  }
}

/** A new element of `type` with sensible defaults, top-left at (`xMm`, `yMm`). */
export function newElement(template: PrintTemplate, type: ElementType, xMm: number, yMm: number): TemplateElement {
  const id = createId(template, type);
  const base = { id, xMm: round(xMm), yMm: round(yMm) };
  switch (type) {
    case "text":
      return { ...base, type, widthMm: 40, heightMm: 8, text: "Text", fontSizePt: 10 };
    case "barcode":
      return { ...base, type, widthMm: 50, heightMm: 15, symbology: "code128", value: "123456789012" };
    case "line":
      return { ...base, type, widthMm: 40, heightMm: 2, direction: "horizontal", thicknessMm: 0.3 };
    case "rect":
      return { ...base, type, widthMm: 30, heightMm: 20, borderMm: 0.3 };
    case "image":
      return { ...base, type, widthMm: 20, heightMm: 20, src: "" };
    case "table":
      return {
        ...base,
        type,
        widthMm: 80,
        heightMm: 12,
        rows: "items",
        columns: [
          { header: "Name", value: "{{name}}", widthMm: 50 },
          { header: "Qty", value: "{{qty}}", widthMm: 30, align: "right" },
        ],
      };
  }
}

/** Copies for paste/duplicate: fresh ids, shifted by `offsetMm`. */
export function cloneElements(
  template: PrintTemplate,
  elements: readonly TemplateElement[],
  offsetMm: number,
): TemplateElement[] {
  const result: TemplateElement[] = [];
  let working: PrintTemplate = template;
  for (const element of elements) {
    const id = createId(working, element.type);
    const copy: TemplateElement = {
      ...structuredClone(element),
      id,
      xMm: round(element.xMm + offsetMm),
      yMm: round(element.yMm + offsetMm),
    };
    result.push(copy);
    working = { ...working, elements: [...working.elements, copy] };
  }
  return result;
}

/** Rounds to 0.1 mm, the precision templates are edited in. */
export function round(mm: number): number {
  return Math.round(mm * 10) / 10;
}

// ---------------------------------------------------------------------------
// Data binding (mirrors `crates/agent/src/template`; see docs/templates.md)

const PLACEHOLDER = /\{\{\s*([^{}]*?)\s*\}\}/g;

/** Value at a dot path (`a.b.0.c`); `undefined` when missing. */
export function lookup(data: unknown, path: string): unknown {
  if (path === "") return data;
  let value: unknown = data;
  for (const key of path.split(".")) {
    if (value === null || typeof value !== "object") return undefined;
    value = (value as Record<string, unknown>)[key];
  }
  return value;
}

/** How a bound value prints: strings as-is, numbers and booleans as JSON, anything else empty. */
export function display(value: unknown): string {
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  return "";
}

/** Replaces `{{path}}` placeholders with values from `data`. */
export function bind(text: string, data: unknown): string {
  return text.replace(PLACEHOLDER, (_, path: string) => display(lookup(data, path)));
}

/** Whether `visibleIf` passes for `data` (non-empty string or array, true, non-zero number). */
export function truthy(value: unknown): boolean {
  if (typeof value === "string") return value !== "";
  if (typeof value === "number") return value !== 0;
  if (typeof value === "boolean") return value;
  if (Array.isArray(value)) return value.length > 0;
  return value !== null && value !== undefined && typeof value === "object";
}

/** The record the canvas binds to: the first one when the sample is a list of records (one page each). */
export function sampleRecord(sample: unknown): unknown {
  return Array.isArray(sample) ? (sample[0] as unknown) : sample;
}

/** Leaf paths of `data` for the field picker (arrays contribute `path` and their first item's fields). */
export function fieldPaths(data: unknown, prefix = "", depth = 0): string[] {
  if (depth > 6 || data === null || typeof data !== "object") return prefix === "" ? [] : [prefix];
  if (Array.isArray(data)) return prefix === "" ? [] : [prefix];
  const paths: string[] = [];
  for (const [key, value] of Object.entries(data as Record<string, unknown>)) {
    const path = prefix === "" ? key : `${prefix}.${key}`;
    paths.push(...fieldPaths(value, path, depth + 1));
  }
  return paths;
}

// ---------------------------------------------------------------------------
// Page presets

export interface PagePreset {
  /** i18n key suffix or literal size label. */
  id: string;
  widthMm: number;
  heightMm: number | null;
}

export const PAGE_PRESETS: readonly PagePreset[] = [
  { id: "100x150", widthMm: 100, heightMm: 150 },
  { id: "100x100", widthMm: 100, heightMm: 100 },
  { id: "100x180", widthMm: 100, heightMm: 180 },
  { id: "76x130", widthMm: 76, heightMm: 130 },
  { id: "60x40", widthMm: 60, heightMm: 40 },
  { id: "50x30", widthMm: 50, heightMm: 30 },
  { id: "40x30", widthMm: 40, heightMm: 30 },
  { id: "a4", widthMm: 210, heightMm: 297 },
  { id: "a5", widthMm: 148, heightMm: 210 },
  { id: "receipt80", widthMm: 72, heightMm: null },
  { id: "receipt58", widthMm: 48, heightMm: null },
];

// ---------------------------------------------------------------------------
// Draft autosave

const DRAFT_KEY = "oneosx.designer.draft";

export interface Draft {
  template: PrintTemplate;
  sampleText: string;
  /** Changed since it was last exported or copied. */
  dirty: boolean;
}

export function loadDraft(): Draft | null {
  try {
    const raw = localStorage.getItem(DRAFT_KEY);
    if (raw === null) return null;
    const draft = JSON.parse(raw) as Partial<Draft> | null;
    return draft?.template?.version === 1 && typeof draft.sampleText === "string"
      ? { template: draft.template, sampleText: draft.sampleText, dirty: draft.dirty === true }
      : null;
  } catch {
    return null;
  }
}

export function saveDraft(draft: Draft): void {
  try {
    localStorage.setItem(DRAFT_KEY, JSON.stringify(draft));
  } catch {
    // Storage full or unavailable (large background image): the draft is not kept.
  }
}

export function clearDraft(): void {
  try {
    localStorage.removeItem(DRAFT_KEY);
  } catch {
    // Unavailable storage has nothing to clear.
  }
}
