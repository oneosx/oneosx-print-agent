// Left panel, "layers" tab: elements top layer first, with rename, drag
// reordering and hide/lock toggles.

import { Eye, EyeOff, GripVertical, Layers, Lock, LockOpen } from "lucide-react";
import { useState, type DragEvent, type KeyboardEvent } from "react";

import type { TemplateElement } from "../api";
import { t } from "../i18n/designer";
import { CONTROL_CLASS, IconButton } from "./controls";
import { PALETTE_ICONS, paletteItemOf, paletteLabel } from "./palette";
import { useDesigner } from "./state";

const LAYER_MIME = "application/x-oneosx-layer";

/** What the row shows when the layer has no name: its content, else its kind. */
function layerLabel(element: TemplateElement): string {
  if (element.name) return element.name;
  const content =
    element.type === "text"
      ? element.text
      : element.type === "barcode"
        ? element.value
        : element.type === "table"
          ? element.rows
          : "";
  const line = content.split("\n", 1)[0]?.trim() ?? "";
  return line === "" ? paletteLabel(paletteItemOf(element)) : line;
}

export function LayersPanel({ onPointerSelect }: { onPointerSelect: () => void }) {
  const { state, dispatch } = useDesigner();
  const { elements } = state.template;
  const [renaming, setRenaming] = useState<string | null>(null);
  const [drop, setDrop] = useState<{ id: string; above: boolean } | null>(null);
  const selection = new Set(state.selection);
  // Top layer first, like every drawing tool.
  const rows = [...elements].reverse();

  if (elements.length === 0) {
    return (
      <div className="flex flex-col items-center px-6 py-10 text-center">
        <span className="mb-3 flex size-10 items-center justify-center rounded-xl border border-line bg-surface text-fg-subtle elevation-card">
          <Layers className="size-5" strokeWidth={1.75} aria-hidden />
        </span>
        <p className="text-[13px] font-medium text-fg">{t("layersEmpty")}</p>
        <p className="mt-1 text-xs leading-4 text-fg-muted">{t("layersEmptyHint")}</p>
      </div>
    );
  }

  const onDrop = (event: DragEvent, target: TemplateElement) => {
    const id = event.dataTransfer.getData(LAYER_MIME);
    const above = drop?.above ?? true;
    setDrop(null);
    if (!id || id === target.id) return;
    event.preventDefault();
    // Index in paint order once the moved element is taken out; "above" in
    // the list means painted after the target.
    const rest = elements.filter((e) => e.id !== id);
    const index = rest.findIndex((e) => e.id === target.id);
    if (index >= 0) dispatch({ type: "move", id, index: above ? index + 1 : index });
  };

  const onKeyDown = (event: KeyboardEvent, element: TemplateElement) => {
    if (event.altKey && (event.key === "ArrowUp" || event.key === "ArrowDown")) {
      event.preventDefault();
      dispatch({ type: "reorder", ids: [element.id], to: event.key === "ArrowUp" ? "forward" : "backward" });
    } else if (event.key === "F2") {
      event.preventDefault();
      setRenaming(element.id);
    }
  };

  return (
    <ul aria-label={t("tabLayers")} className="flex flex-col gap-px p-2" title={t("layerReorderHint")}>
      {rows.map((element) => {
        const Icon = PALETTE_ICONS[paletteItemOf(element)];
        const selected = selection.has(element.id);
        const indicator =
          drop?.id === element.id ? (drop.above ? "shadow-[inset_0_2px_0_var(--color-accent)]" : "shadow-[inset_0_-2px_0_var(--color-accent)]") : "";
        return (
          <li
            key={element.id}
            draggable={renaming !== element.id}
            onDragStart={(event) => {
              event.dataTransfer.setData(LAYER_MIME, element.id);
              event.dataTransfer.effectAllowed = "move";
            }}
            onDragOver={(event) => {
              if (!event.dataTransfer.types.includes(LAYER_MIME)) return;
              event.preventDefault();
              const rect = event.currentTarget.getBoundingClientRect();
              const above = event.clientY < rect.top + rect.height / 2;
              if (drop?.id !== element.id || drop.above !== above) setDrop({ id: element.id, above });
            }}
            onDragLeave={(event) => {
              if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDrop(null);
            }}
            onDragEnd={() => {
              setDrop(null);
            }}
            onDrop={(event) => {
              onDrop(event, element);
            }}
            className={`group flex h-8 items-center gap-1 rounded-md pr-1 pl-0.5 transition-colors duration-100 ${indicator} ${
              selected ? "bg-accent-soft text-accent-text" : "text-fg hover:bg-surface-2"
            }`}
          >
            <GripVertical
              className="size-3.5 shrink-0 cursor-grab text-fg-subtle opacity-0 group-hover:opacity-100"
              aria-hidden
            />
            {renaming === element.id ? (
              <input
                autoFocus
                aria-label={t("layerName")}
                defaultValue={element.name ?? ""}
                placeholder={layerLabel(element)}
                maxLength={100}
                onFocus={(event) => {
                  event.currentTarget.select();
                }}
                onBlur={(event) => {
                  const name = event.currentTarget.value.trim();
                  setRenaming(null);
                  if (name !== (element.name ?? "")) {
                    dispatch({ type: "update", ids: [element.id], patch: { name: name === "" ? undefined : name } });
                  }
                }}
                onKeyDown={(event) => {
                  if (event.key === "Enter") event.currentTarget.blur();
                  if (event.key === "Escape") {
                    event.stopPropagation();
                    event.currentTarget.value = element.name ?? "";
                    event.currentTarget.blur();
                  }
                }}
                className={`${CONTROL_CLASS} h-7 px-2`}
              />
            ) : (
              <button
                type="button"
                aria-pressed={selected}
                onClick={(event) => {
                  dispatch({ type: "select", ids: [element.id], additive: event.shiftKey || event.metaKey || event.ctrlKey });
                  // Pointer users continue on the canvas (its shortcuts need focus);
                  // keyboard users stay in the list.
                  if (event.detail > 0) onPointerSelect();
                }}
                onDoubleClick={() => {
                  setRenaming(element.id);
                }}
                onKeyDown={(event) => {
                  onKeyDown(event, element);
                }}
                className={`focus-ring flex h-7 min-w-0 flex-1 cursor-default items-center gap-2 rounded px-1.5 text-left text-[13px] ${
                  element.hidden ? "opacity-50" : ""
                }`}
              >
                <Icon className="size-3.5 shrink-0" strokeWidth={1.9} aria-hidden />
                <span className="truncate">{layerLabel(element)}</span>
              </button>
            )}
            <IconButton
              icon={element.hidden ? EyeOff : Eye}
              label={element.hidden ? t("layerShow") : t("layerHide")}
              pressed={element.hidden === true}
              className={element.hidden ? "" : "opacity-0 group-focus-within:opacity-100 group-hover:opacity-100 focus-visible:opacity-100"}
              onClick={() => {
                dispatch({ type: "update", ids: [element.id], patch: { hidden: element.hidden ? undefined : true } });
              }}
            />
            <IconButton
              icon={element.locked ? Lock : LockOpen}
              label={element.locked ? t("layerUnlock") : t("layerLock")}
              pressed={element.locked === true}
              className={element.locked ? "" : "opacity-0 group-focus-within:opacity-100 group-hover:opacity-100 focus-visible:opacity-100"}
              onClick={() => {
                dispatch({ type: "update", ids: [element.id], patch: { locked: element.locked ? undefined : true } });
              }}
            />
          </li>
        );
      })}
    </ul>
  );
}
