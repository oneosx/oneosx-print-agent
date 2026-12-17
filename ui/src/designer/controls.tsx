// Compact form controls of the designer panels. Text fields bracket their
// edits in one undo step per focus; number fields commit on Enter or blur.

import { Check, type LucideIcon } from "lucide-react";
import { useId, useState, type KeyboardEvent, type ReactNode } from "react";

import { Switch } from "../desktop/ui";
import { t } from "../i18n/designer";
import { setFieldTarget, type FieldMode } from "./fields";
import { useDesigner } from "./state";

export const CONTROL_CLASS =
  "block h-8 w-full min-w-0 rounded-lg border border-line-strong bg-surface px-2.5 text-[13px] text-fg transition-[border-color,box-shadow] duration-150 placeholder:text-fg-subtle hover:border-fg-subtle/50 focus:border-accent focus:ring-3 focus:ring-accent/20 focus:outline-none disabled:opacity-50 aria-invalid:border-danger-solid aria-invalid:ring-danger-solid/20 dark:bg-well";

/** Makes the shared `Select` as compact as the other panel controls. */
export const COMPACT_SELECT = "[&>button]:h-8 [&>button]:rounded-lg [&>button]:text-[13px] [&>button]:shadow-none";

/** A labelled control: the label names the control through `id`. */
export function Prop({
  label,
  hint,
  error,
  children,
  className = "",
}: {
  label: string;
  hint?: string | undefined;
  error?: string | null | undefined;
  children: (id: string, describedBy: string | undefined) => ReactNode;
  className?: string;
}) {
  const id = useId();
  const noteId = `${id}-note`;
  const note = error ?? hint;
  return (
    <div className={`flex min-w-0 flex-col gap-1 ${className}`}>
      <label htmlFor={id} className="text-xs font-medium text-fg-muted">
        {label}
      </label>
      {children(id, note ? noteId : undefined)}
      {note && (
        <p id={noteId} className={`text-xs leading-4 ${error ? "text-danger" : "text-fg-subtle"}`}>
          {note}
        </p>
      )}
    </div>
  );
}

/** A group of properties under a small heading. */
export function PropGroup({ title, actions, children }: { title: string; actions?: ReactNode; children: ReactNode }) {
  return (
    <section className="border-b border-line px-4 py-3.5 last:border-b-0">
      <div className="mb-2.5 flex min-h-6 items-center justify-between gap-2">
        <h3 className="text-xs font-semibold tracking-wide text-fg">{title}</h3>
        {actions && <div className="flex items-center gap-0.5">{actions}</div>}
      </div>
      <div className="flex flex-col gap-3">{children}</div>
    </section>
  );
}

function format(value: number): string {
  return String(Math.round(value * 100) / 100);
}

/**
 * Number field with a unit. Typing is free; Enter or blur commits a value in
 * `min..=max` (rounded to `step`), anything else reverts. ↑/↓ step, Shift×10.
 * `value === undefined` shows the selection's differing values as "mixed".
 */
export function NumberInput({
  id,
  value,
  onChange,
  min,
  max,
  step = 0.1,
  unit,
  label,
  describedBy,
  disabled = false,
  placeholder,
}: {
  id?: string | undefined;
  value: number | undefined;
  onChange: (value: number) => void;
  min: number;
  max: number;
  step?: number;
  unit?: string;
  /** Accessible name when there is no `<label for>`. */
  label?: string;
  describedBy?: string | undefined;
  disabled?: boolean;
  placeholder?: string;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  const shown = draft ?? (value === undefined ? "" : format(value));
  const parsed = draft === null ? value : Number(draft.trim().replace(",", "."));
  const invalid =
    draft !== null && (draft.trim() === "" || parsed === undefined || !Number.isFinite(parsed) || parsed < min || parsed > max);

  const snap = (n: number) => Math.min(max, Math.max(min, Math.round(n / step) * step));
  const commit = () => {
    if (draft !== null && !invalid && parsed !== undefined) {
      const next = Number(format(snap(parsed)));
      if (next !== value) onChange(next);
    }
    setDraft(null);
  };

  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "Enter") {
      commit();
      event.currentTarget.select();
    } else if (event.key === "Escape" && draft !== null) {
      event.stopPropagation();
      setDraft(null);
    } else if (event.key === "ArrowUp" || event.key === "ArrowDown") {
      event.preventDefault();
      const base = invalid || parsed === undefined ? (value ?? min) : parsed;
      const delta = (event.key === "ArrowUp" ? step : -step) * (event.shiftKey ? 10 : 1);
      const next = Number(format(snap(base + delta)));
      setDraft(null);
      if (next !== value) onChange(next);
    }
  };

  return (
    <div className="relative min-w-0">
      <input
        id={id}
        type="text"
        inputMode="decimal"
        autoComplete="off"
        spellCheck={false}
        value={shown}
        placeholder={value === undefined ? (placeholder ?? t("mixed")) : placeholder}
        aria-label={label}
        aria-describedby={describedBy}
        aria-invalid={invalid || undefined}
        disabled={disabled}
        onFocus={(event) => {
          setDraft(shown);
          event.currentTarget.select();
        }}
        onChange={(event) => {
          setDraft(event.target.value);
        }}
        onBlur={commit}
        onKeyDown={onKeyDown}
        className={`${CONTROL_CLASS} tabular-nums ${unit ? "pr-9" : ""}`}
      />
      {unit && (
        <span className="pointer-events-none absolute top-1/2 right-2.5 -translate-y-1/2 text-xs text-fg-subtle">
          {unit}
        </span>
      )}
    </div>
  );
}

/**
 * Text field (or textarea) whose typing is one undo step per focus. With
 * `bind`, the data panel's field chips insert into it.
 */
export function TextInput({
  id,
  value,
  onChange,
  multiline = false,
  rows = 3,
  bind,
  placeholder,
  label,
  describedBy,
  mono = false,
  disabled = false,
  maxLength,
}: {
  id?: string | undefined;
  value: string;
  onChange: (value: string) => void;
  multiline?: boolean;
  rows?: number;
  bind?: FieldMode;
  placeholder?: string | undefined;
  label?: string;
  describedBy?: string | undefined;
  mono?: boolean;
  disabled?: boolean;
  maxLength?: number;
}) {
  const { dispatch } = useDesigner();
  const shared = {
    id,
    value,
    placeholder,
    disabled,
    maxLength,
    spellCheck: false,
    autoComplete: "off",
    "aria-label": label,
    "aria-describedby": describedBy,
    onFocus: (event: { currentTarget: HTMLInputElement | HTMLTextAreaElement }) => {
      dispatch({ type: "beginGesture" });
      if (bind) setFieldTarget({ input: event.currentTarget, mode: bind, apply: onChange });
    },
    onBlur: () => {
      dispatch({ type: "endGesture" });
    },
    onChange: (event: { target: HTMLInputElement | HTMLTextAreaElement }) => {
      onChange(event.target.value);
    },
  };
  const font = mono ? "font-mono text-xs" : "";
  return multiline ? (
    <textarea {...shared} rows={rows} className={`${CONTROL_CLASS} h-auto resize-y py-1.5 leading-5 ${font}`} />
  ) : (
    <input type="text" {...shared} className={`${CONTROL_CLASS} ${font}`} />
  );
}

/** Small icon-only button with a tooltip; `pressed` makes it a toggle. */
export function IconButton({
  icon: Icon,
  label,
  onClick,
  pressed,
  disabled = false,
  className = "",
}: {
  icon: LucideIcon;
  label: string;
  onClick: () => void;
  pressed?: boolean;
  disabled?: boolean;
  className?: string;
}) {
  return (
    <button
      type="button"
      title={label}
      aria-label={label}
      aria-pressed={pressed}
      disabled={disabled}
      onClick={onClick}
      className={`focus-ring inline-flex size-7 shrink-0 cursor-default items-center justify-center rounded-md transition-colors duration-150 disabled:pointer-events-none disabled:opacity-40 ${
        pressed === true
          ? "bg-accent-soft text-accent-text ring-1 ring-accent-line ring-inset"
          : "text-fg-muted hover:bg-surface-2 hover:text-fg"
      } ${className}`}
    >
      <Icon className="size-4" strokeWidth={1.9} aria-hidden />
    </button>
  );
}

/** A switch with its label (and optional hint) on one row. */
export function SwitchRow({
  label,
  hint,
  checked,
  onChange,
  disabled = false,
}: {
  label: string;
  hint?: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
}) {
  const id = useId();
  return (
    <div className="flex items-center justify-between gap-3">
      <div className="min-w-0">
        <p id={`${id}-label`} className="text-[13px] text-fg">
          {label}
        </p>
        {hint && (
          <p id={`${id}-hint`} className="text-xs leading-4 text-fg-subtle">
            {hint}
          </p>
        )}
      </div>
      <Switch
        checked={checked}
        onChange={onChange}
        disabled={disabled}
        labelledBy={`${id}-label`}
        {...(hint ? { describedBy: `${id}-hint` } : {})}
      />
    </div>
  );
}

/** Colours that print well on labels and documents; anything else through the custom picker. */
const PALETTE = ["#000000", "#404040", "#808080", "#c0c0c0", "#ffffff", "#d32f2f", "#1f5fbf"] as const;

/**
 * Colour as a radio group of swatches, a custom colour picker and, with
 * `allowNone`, "none" (`undefined`).
 */
export function ColorInput({
  label,
  value,
  onChange,
  allowNone = false,
  fallback = "#000000",
}: {
  label: string;
  value: string | undefined;
  onChange: (value: string | undefined) => void;
  allowNone?: boolean;
  /** The colour `undefined` prints as when there is no "none". */
  fallback?: string;
}) {
  const { dispatch } = useDesigner();
  const current = (value ?? (allowNone ? undefined : fallback))?.toLowerCase();
  const custom = current !== undefined && !(PALETTE as readonly string[]).includes(current);
  const swatch = (selected: boolean) =>
    `focus-ring relative inline-flex size-5 shrink-0 cursor-default items-center justify-center rounded-md ring-1 ring-inset transition-shadow duration-150 ${
      selected ? "ring-2 ring-accent ring-offset-1 ring-offset-surface" : "ring-line-strong hover:ring-fg-subtle"
    }`;
  return (
    <div role="radiogroup" aria-label={label} className="flex flex-wrap items-center gap-1.5">
      {allowNone && (
        <button
          type="button"
          role="radio"
          aria-checked={current === undefined}
          aria-label={t("none")}
          title={t("none")}
          onClick={() => {
            onChange(undefined);
          }}
          className={`${swatch(current === undefined)} bg-surface`}
        >
          <span aria-hidden className="h-px w-4 rotate-45 bg-danger-solid" />
        </button>
      )}
      {PALETTE.map((color) => (
        <button
          key={color}
          type="button"
          role="radio"
          aria-checked={current === color}
          aria-label={color}
          title={color}
          onClick={() => {
            onChange(color);
          }}
          style={{ backgroundColor: color }}
          className={swatch(current === color)}
        >
          {current === color && (
            <Check
              className={`size-3 ${color === "#ffffff" || color === "#c0c0c0" ? "text-black" : "text-white"}`}
              strokeWidth={2.5}
              aria-hidden
            />
          )}
        </button>
      ))}
      <label
        title={t("customColor")}
        className={`${swatch(custom)} overflow-hidden bg-[conic-gradient(#ef4444,#f59e0b,#22c55e,#3b82f6,#a855f7,#ef4444)] focus-within:outline-2 focus-within:outline-offset-2 focus-within:outline-ring`}
        style={custom ? { background: current } : undefined}
      >
        <span className="sr-only">{t("customColor")}</span>
        <input
          type="color"
          value={current ?? fallback}
          // Dragging in the system picker is one undo step.
          onFocus={() => {
            dispatch({ type: "beginGesture" });
          }}
          onBlur={() => {
            dispatch({ type: "endGesture" });
          }}
          onChange={(event) => {
            onChange(event.target.value);
          }}
          className="absolute inset-0 size-full cursor-default opacity-0"
        />
      </label>
    </div>
  );
}
