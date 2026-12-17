// Clipboard and selection commands shared by the canvas (keyboard, context
// menu) and the designer toolbar. The clipboard lives in memory for the
// window; pasting again keeps shifting the copies so they do not stack.

import type { Dispatch } from "react";

import type { TemplateElement } from "../../api";
import { cloneElements, selectedElements, type DesignerAction, type DesignerState } from "../state";

/** How far each paste or duplicate is shifted, in mm. */
const PASTE_OFFSET_MM = 2;

let clipboard: TemplateElement[] = [];
/** Pastes since the last copy; a cut pastes the first copy in place. */
let pastes = 0;

export function hasClipboard(): boolean {
  return clipboard.length > 0;
}

export function copySelection(state: DesignerState): void {
  const elements = selectedElements(state);
  if (elements.length === 0) return;
  clipboard = structuredClone(elements);
  pastes = 0;
}

export function cutSelection(state: DesignerState, dispatch: Dispatch<DesignerAction>): void {
  const elements = selectedElements(state).filter((element) => element.locked !== true);
  if (elements.length === 0) return;
  clipboard = structuredClone(elements);
  pastes = -1;
  dispatch({ type: "remove", ids: elements.map((element) => element.id) });
}

export function pasteClipboard(state: DesignerState, dispatch: Dispatch<DesignerAction>): void {
  if (clipboard.length === 0) return;
  pastes += 1;
  dispatch({ type: "paste", elements: cloneElements(state.template, clipboard, pastes * PASTE_OFFSET_MM) });
}

export function duplicateSelection(state: DesignerState, dispatch: Dispatch<DesignerAction>): void {
  const elements = selectedElements(state);
  if (elements.length === 0) return;
  dispatch({ type: "paste", elements: cloneElements(state.template, elements, PASTE_OFFSET_MM) });
}

export function deleteSelection(state: DesignerState, dispatch: Dispatch<DesignerAction>): void {
  const ids = selectedElements(state)
    .filter((element) => element.locked !== true)
    .map((element) => element.id);
  if (ids.length > 0) dispatch({ type: "remove", ids });
}
