// Right-click menu of the canvas, styled like the app's popovers.

import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";

export interface MenuItem {
  label: string;
  /** Shortcut hint, already formatted for the platform. */
  shortcut?: string;
  disabled?: boolean;
  danger?: boolean;
  run: () => void;
}

/** `null` draws a separator. */
export type MenuEntry = MenuItem | null;

const MARGIN = 8;

export function ContextMenu({
  x,
  y,
  entries,
  label,
  onClose,
}: {
  x: number;
  y: number;
  entries: readonly MenuEntry[];
  label: string;
  onClose: () => void;
}) {
  const menu = useRef<HTMLDivElement>(null);
  const [active, setActive] = useState(-1);
  const enabled = entries.flatMap((entry, index) => (entry !== null && entry.disabled !== true ? [index] : []));

  // Keeps the menu inside the window, flipping at the right and bottom edges.
  useLayoutEffect(() => {
    const element = menu.current;
    if (!element) return;
    const { width, height } = element.getBoundingClientRect();
    const left = x + width + MARGIN > window.innerWidth ? Math.max(MARGIN, x - width) : x;
    const top = y + height + MARGIN > window.innerHeight ? Math.max(MARGIN, y - height) : y;
    element.style.left = `${String(left)}px`;
    element.style.top = `${String(top)}px`;
    element.style.transformOrigin = `${left < x ? "right" : "left"} ${top < y ? "bottom" : "top"}`;
    element.focus();
  }, [x, y]);

  useEffect(() => {
    const close = (event: Event): void => {
      if (event.target instanceof Node && menu.current?.contains(event.target)) return;
      onClose();
    };
    window.addEventListener("pointerdown", close, true);
    window.addEventListener("wheel", onClose, { capture: true, passive: true });
    window.addEventListener("resize", onClose);
    window.addEventListener("blur", onClose);
    return () => {
      window.removeEventListener("pointerdown", close, true);
      window.removeEventListener("wheel", onClose, true);
      window.removeEventListener("resize", onClose);
      window.removeEventListener("blur", onClose);
    };
  }, [onClose]);

  const run = (item: MenuItem): void => {
    onClose();
    item.run();
  };

  return createPortal(
    <div
      ref={menu}
      role="menu"
      aria-label={label}
      tabIndex={-1}
      style={{ left: x, top: y }}
      onContextMenu={(event) => {
        event.preventDefault();
      }}
      onKeyDown={(event) => {
        const position = enabled.indexOf(active);
        if (event.key === "Escape" || event.key === "Tab") {
          onClose();
        } else if (event.key === "ArrowDown") {
          setActive(enabled[(position + 1) % enabled.length] ?? -1);
        } else if (event.key === "ArrowUp") {
          setActive(enabled[(position - 1 + enabled.length) % enabled.length] ?? -1);
        } else if (event.key === "Enter" || event.key === " ") {
          const item = entries[active];
          if (item) run(item);
        } else {
          return;
        }
        event.preventDefault();
        event.stopPropagation();
      }}
      className="fixed z-50 flex min-w-48 animate-popover-in flex-col rounded-xl border border-line bg-overlay p-1 text-fg elevation-pop outline-none select-none"
    >
      {entries.map((entry, index) =>
        entry === null ? (
          <div key={index} role="separator" className="mx-2 my-1 h-px bg-line" />
        ) : (
          <div
            key={index}
            role="menuitem"
            aria-disabled={entry.disabled === true || undefined}
            onPointerMove={() => {
              if (entry.disabled !== true && index !== active) setActive(index);
            }}
            onPointerLeave={() => {
              setActive(-1);
            }}
            onClick={() => {
              if (entry.disabled !== true) run(entry);
            }}
            className={`flex h-8 cursor-default items-center gap-6 rounded-lg px-2.5 text-[13px] ${
              entry.disabled === true
                ? "text-fg-subtle opacity-55"
                : entry.danger === true
                  ? "text-danger"
                  : ""
            } ${index === active ? (entry.danger === true ? "bg-danger-soft" : "bg-surface-3/70 dark:bg-surface-3") : ""}`}
          >
            <span className="min-w-0 flex-1 truncate">{entry.label}</span>
            {entry.shortcut !== undefined && (
              <span className="shrink-0 font-sans text-xs text-fg-subtle tabular-nums">{entry.shortcut}</span>
            )}
          </div>
        ),
      )}
    </div>,
    document.body,
  );
}
