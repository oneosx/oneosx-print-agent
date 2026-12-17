// Floating view controls in the canvas corner: grid, snapping, zoom.

import { Grid3x3, Magnet, Maximize, Minus, Plus, type LucideIcon } from "lucide-react";

import { t } from "../../i18n/designer";

function ToolButton({
  icon: Icon,
  label,
  pressed,
  onClick,
}: {
  icon: LucideIcon;
  label: string;
  pressed?: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      title={label}
      aria-label={label}
      aria-pressed={pressed}
      onClick={onClick}
      className={`focus-ring inline-flex size-7 cursor-default items-center justify-center rounded-lg transition-colors duration-150 ${
        pressed === true
          ? "bg-accent-soft text-accent-text"
          : "text-fg-muted hover:bg-surface-2 hover:text-fg dark:hover:bg-surface-3"
      }`}
    >
      <Icon className="size-4" strokeWidth={1.9} aria-hidden />
    </button>
  );
}

export function ViewBar({
  zoomPercent,
  grid,
  snap,
  onGrid,
  onSnap,
  onZoomIn,
  onZoomOut,
  onActualSize,
  onFit,
}: {
  zoomPercent: number;
  grid: boolean;
  snap: boolean;
  onGrid: () => void;
  onSnap: () => void;
  onZoomIn: () => void;
  onZoomOut: () => void;
  onActualSize: () => void;
  onFit: () => void;
}) {
  return (
    <div
      // Pointer and wheel input here must not reach the canvas underneath.
      onPointerDown={(event) => {
        event.stopPropagation();
      }}
      onWheel={(event) => {
        event.stopPropagation();
      }}
      onContextMenu={(event) => {
        event.stopPropagation();
        event.preventDefault();
      }}
      className="absolute right-3 bottom-3 z-10 flex items-center gap-0.5 rounded-xl border border-line bg-overlay/95 p-1 elevation-pop backdrop-blur select-none"
    >
      <ToolButton icon={Grid3x3} label={t("canvasGrid")} pressed={grid} onClick={onGrid} />
      <ToolButton icon={Magnet} label={t("canvasSnap")} pressed={snap} onClick={onSnap} />
      <div className="mx-1 h-4 w-px bg-line" aria-hidden />
      <ToolButton icon={Minus} label={t("canvasZoomOut")} onClick={onZoomOut} />
      <button
        type="button"
        title={t("canvasActualSize")}
        onClick={onActualSize}
        className="focus-ring inline-flex h-7 min-w-13 cursor-default items-center justify-center rounded-lg px-1.5 text-xs font-medium text-fg-muted tabular-nums transition-colors duration-150 hover:bg-surface-2 hover:text-fg dark:hover:bg-surface-3"
      >
        {zoomPercent}%
      </button>
      <ToolButton icon={Plus} label={t("canvasZoomIn")} onClick={onZoomIn} />
      <ToolButton icon={Maximize} label={t("canvasFit")} onClick={onFit} />
    </div>
  );
}
