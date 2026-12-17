// Top toolbar: file menu, undo/redo, adding elements, alignment, preview and print.

import {
  AlignEndHorizontal,
  AlignEndVertical,
  AlignHorizontalDistributeCenter,
  AlignHorizontalJustifyCenter,
  AlignStartHorizontal,
  AlignStartVertical,
  AlignVerticalDistributeCenter,
  AlignVerticalJustifyCenter,
  ChevronDown,
  Code,
  Copy,
  Eye,
  FileDown,
  FileJson,
  FilePlus,
  FolderOpen,
  Printer,
  Redo2,
  Undo2,
  type LucideIcon,
} from "lucide-react";
import { useId, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import { createPortal } from "react-dom";

import { Button } from "../desktop/ui";
import { t, type DesignerMessageKey } from "../i18n/designer";
import { IconButton } from "./controls";
import { PALETTE, PALETTE_ICONS, PALETTE_MIME, paletteLabel, type PaletteItem } from "./palette";
import { round, selectedElements, useDesigner, type DesignerState, type ElementPatch } from "./state";

export interface FileActions {
  newTemplate: () => void;
  open: () => void;
  importJson: () => void;
  exportFile: () => void;
  copyJson: () => void;
  copySdk: () => void;
}

type Arrange = "left" | "center" | "right" | "top" | "middle" | "bottom" | "distributeH" | "distributeV";

const ARRANGE: readonly { kind: Arrange; icon: LucideIcon; label: DesignerMessageKey }[] = [
  { kind: "left", icon: AlignStartVertical, label: "alignLeft" },
  { kind: "center", icon: AlignHorizontalJustifyCenter, label: "alignCenter" },
  { kind: "right", icon: AlignEndVertical, label: "alignRight" },
  { kind: "top", icon: AlignStartHorizontal, label: "alignTop" },
  { kind: "middle", icon: AlignVerticalJustifyCenter, label: "alignMiddle" },
  { kind: "bottom", icon: AlignEndHorizontal, label: "alignBottom" },
  { kind: "distributeH", icon: AlignHorizontalDistributeCenter, label: "distributeH" },
  { kind: "distributeV", icon: AlignVerticalDistributeCenter, label: "distributeV" },
];

/**
 * Moves the selection: one element aligns to the page, several to their
 * common bounds; distributing (three or more) evens the gaps. Declared boxes,
 * rotation ignored. `null` when the operation does not apply.
 */
function arrange(state: DesignerState, kind: Arrange): Record<string, ElementPatch> | null {
  const elements = selectedElements(state);
  const { page } = state.template;
  const distribute = kind === "distributeH" || kind === "distributeV";
  if (elements.length === 0 || (distribute && elements.length < 3)) return null;
  const vertical = kind === "top" || kind === "middle" || kind === "bottom" || kind === "distributeV";
  // A continuous page has no bottom to align to.
  if (elements.length === 1 && vertical && page.heightMm === null) return null;

  const changes: Record<string, ElementPatch> = {};
  if (distribute) {
    const [pos, size] = kind === "distributeH" ? (["xMm", "widthMm"] as const) : (["yMm", "heightMm"] as const);
    const sorted = [...elements].sort((a, b) => a[pos] - b[pos]);
    const first = sorted[0];
    const last = sorted.at(-1);
    if (!first || !last) return null;
    const span = Math.max(...sorted.map((e) => e[pos] + e[size])) - first[pos];
    const gap = (span - sorted.reduce((sum, e) => sum + e[size], 0)) / (sorted.length - 1);
    let at = first[pos];
    for (const element of sorted) {
      changes[element.id] = { [pos]: round(at) };
      at += element[size] + gap;
    }
    return changes;
  }

  const bounds =
    elements.length === 1
      ? { left: 0, top: 0, right: page.widthMm, bottom: page.heightMm ?? 0 }
      : {
          left: Math.min(...elements.map((e) => e.xMm)),
          top: Math.min(...elements.map((e) => e.yMm)),
          right: Math.max(...elements.map((e) => e.xMm + e.widthMm)),
          bottom: Math.max(...elements.map((e) => e.yMm + e.heightMm)),
        };
  for (const e of elements) {
    switch (kind) {
      case "left":
        changes[e.id] = { xMm: round(bounds.left) };
        break;
      case "center":
        changes[e.id] = { xMm: round((bounds.left + bounds.right - e.widthMm) / 2) };
        break;
      case "right":
        changes[e.id] = { xMm: round(bounds.right - e.widthMm) };
        break;
      case "top":
        changes[e.id] = { yMm: round(bounds.top) };
        break;
      case "middle":
        changes[e.id] = { yMm: round((bounds.top + bounds.bottom - e.heightMm) / 2) };
        break;
      case "bottom":
        changes[e.id] = { yMm: round(bounds.bottom - e.heightMm) };
        break;
    }
  }
  return changes;
}

function Divider() {
  return <span aria-hidden className="mx-1.5 h-5 w-px shrink-0 bg-line-strong/70" />;
}

export function Toolbar({
  file,
  onAdd,
  onPreview,
  onPrint,
}: {
  file: FileActions;
  onAdd: (item: PaletteItem) => void;
  onPreview: () => void;
  onPrint: () => void;
}) {
  const { state, dispatch } = useDesigner();
  const isMac = /Mac|iPhone|iPad/.test(navigator.userAgent);
  const mod = isMac ? "⌘" : "Ctrl+";

  return (
    <div
      role="toolbar"
      aria-label={t("toolbarLabel")}
      className="flex h-12 shrink-0 items-center gap-0.5 overflow-x-auto border-b border-line bg-surface px-3 [scrollbar-width:none]"
    >
      <FileMenu file={file} />
      <Divider />
      <IconButton
        icon={Undo2}
        label={`${t("undo")} (${mod}Z)`}
        disabled={state.past.length === 0}
        onClick={() => {
          dispatch({ type: "undo" });
        }}
      />
      <IconButton
        icon={Redo2}
        label={`${t("redo")} (${isMac ? "⇧⌘Z" : "Ctrl+Y"})`}
        disabled={state.future.length === 0}
        onClick={() => {
          dispatch({ type: "redo" });
        }}
      />
      <Divider />
      <div role="group" aria-label={t("insert")} className="flex items-center gap-0.5">
        {PALETTE.map((item) => {
          const Icon = PALETTE_ICONS[item];
          const label = paletteLabel(item);
          return (
            <button
              key={item}
              type="button"
              draggable
              title={t("insertHint", { name: label })}
              aria-label={label}
              onDragStart={(event) => {
                event.dataTransfer.setData(PALETTE_MIME, item);
                event.dataTransfer.effectAllowed = "copy";
              }}
              onClick={() => {
                onAdd(item);
              }}
              className="focus-ring inline-flex h-8 shrink-0 cursor-default items-center gap-1.5 rounded-md px-2 text-[13px] text-fg-muted transition-colors duration-150 hover:bg-surface-2 hover:text-fg"
            >
              <Icon className="size-4 shrink-0" strokeWidth={1.9} aria-hidden />
              <span className="hidden whitespace-nowrap 2xl:inline">{label}</span>
            </button>
          );
        })}
      </div>
      <Divider />
      <div role="group" aria-label={t("arrange")} title={t("alignHint")} className="flex items-center gap-0.5">
        {ARRANGE.map(({ kind, icon, label }) => {
          const changes = arrange(state, kind);
          return (
            <IconButton
              key={kind}
              icon={icon}
              label={t(label)}
              disabled={changes === null}
              onClick={() => {
                if (changes) dispatch({ type: "updateEach", changes });
              }}
            />
          );
        })}
      </div>
      <div className="ml-auto flex shrink-0 items-center gap-2 pl-3">
        <Button size="sm" icon={Eye} onClick={onPreview}>
          {t("preview")}
        </Button>
        <Button size="sm" variant="primary" icon={Printer} onClick={onPrint}>
          {t("print")}
        </Button>
      </div>
    </div>
  );
}

const MENU_GAP = 4;

/** "File" menu button (WAI-ARIA menu button); the menu is portaled so the scrolling toolbar never clips it. */
function FileMenu({ file }: { file: FileActions }) {
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const menuId = useId();

  const items: readonly ({ icon: LucideIcon; label: DesignerMessageKey; run: () => void } | null)[] = [
    { icon: FilePlus, label: "fileNew", run: file.newTemplate },
    { icon: FolderOpen, label: "fileOpen", run: file.open },
    { icon: FileJson, label: "fileImport", run: file.importJson },
    null,
    { icon: FileDown, label: "fileExport", run: file.exportFile },
    { icon: Copy, label: "fileCopyJson", run: file.copyJson },
    { icon: Code, label: "fileCopySdk", run: file.copySdk },
  ];

  useLayoutEffect(() => {
    const button = trigger.current;
    const list = menu.current;
    if (!open || !button || !list) return;
    const rect = button.getBoundingClientRect();
    list.style.top = `${String(rect.bottom + MENU_GAP)}px`;
    list.style.left = `${String(rect.left)}px`;
    list.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target;
      if (target instanceof Node && !button.contains(target) && !list.contains(target)) setOpen(false);
    };
    const close = () => {
      setOpen(false);
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("resize", close);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("resize", close);
    };
  }, [open]);

  const onMenuKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const entries = [...(menu.current?.querySelectorAll<HTMLElement>('[role="menuitem"]') ?? [])];
    const index = entries.indexOf(document.activeElement as HTMLElement);
    const focus = (i: number) => {
      entries[(i + entries.length) % entries.length]?.focus();
    };
    switch (event.key) {
      case "ArrowDown":
        focus(index + 1);
        break;
      case "ArrowUp":
        focus(index - 1);
        break;
      case "Home":
        focus(0);
        break;
      case "End":
        focus(entries.length - 1);
        break;
      case "Escape":
        setOpen(false);
        trigger.current?.focus();
        break;
      case "Tab":
        setOpen(false);
        return;
      default:
        return;
    }
    event.preventDefault();
    event.stopPropagation();
  };

  return (
    <>
      <button
        ref={trigger}
        type="button"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        onClick={() => {
          setOpen(!open);
        }}
        onKeyDown={(event) => {
          if (event.key === "ArrowDown") {
            event.preventDefault();
            setOpen(true);
          }
        }}
        className="focus-ring inline-flex h-8 shrink-0 cursor-default items-center gap-1 rounded-md px-2.5 text-[13px] font-medium text-fg transition-colors duration-150 select-none hover:bg-surface-2 aria-expanded:bg-surface-2"
      >
        {t("file")}
        <ChevronDown className="-mr-0.5 size-3.5 text-fg-subtle" aria-hidden />
      </button>
      {open &&
        createPortal(
          <div
            ref={menu}
            id={menuId}
            role="menu"
            aria-label={t("file")}
            onKeyDown={onMenuKeyDown}
            className="fixed z-50 flex min-w-44 animate-popover-in flex-col rounded-xl border border-line bg-overlay p-1 text-fg elevation-pop [transform-origin:top_left]"
          >
            {items.map((item, index) =>
              item === null ? (
                <div key={`separator-${String(index)}`} role="separator" className="mx-2 my-1 h-px bg-line" />
              ) : (
                <button
                  key={item.label}
                  type="button"
                  role="menuitem"
                  tabIndex={-1}
                  onClick={() => {
                    setOpen(false);
                    trigger.current?.focus();
                    item.run();
                  }}
                  className="flex h-8 cursor-default items-center gap-2.5 rounded-lg px-2.5 text-left text-[13px] outline-none select-none hover:bg-surface-3/70 focus:bg-surface-3/70 dark:hover:bg-surface-3 dark:focus:bg-surface-3"
                >
                  <item.icon className="size-4 shrink-0 text-fg-muted" strokeWidth={1.9} aria-hidden />
                  {t(item.label)}
                </button>
              ),
            )}
          </div>,
          document.body,
        )}
    </>
  );
}
