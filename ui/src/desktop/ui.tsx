// Shared presentational building blocks of the desktop window. Colors come
// from the semantic tokens in `index.css`, so every piece works in both themes.

import { Check, ChevronDown, CircleAlert, LoaderCircle, X, type LucideIcon } from "lucide-react";
import {
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ButtonHTMLAttributes,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";

import type { IpcError } from "../api";
import { t } from "../i18n/desktop";
import { errorText } from "../i18n/errors";
import { useAction } from "./hooks";

// ---------------------------------------------------------------------------
// Buttons

type ButtonVariant = "primary" | "secondary" | "ghost" | "danger" | "dangerGhost";

const BUTTON_VARIANTS: Record<ButtonVariant, string> = {
  primary: "bg-accent text-accent-fg elevation-raised hover:bg-accent-hover",
  secondary: "border border-line-strong bg-surface text-fg elevation-card hover:bg-surface-2",
  ghost: "text-fg-muted hover:bg-surface-2 hover:text-fg",
  danger: "bg-danger-strong text-accent-fg elevation-raised hover:bg-danger-strong-hover",
  dangerGhost: "text-danger hover:bg-danger-soft",
};

interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: ButtonVariant;
  size?: "sm" | "md";
  icon?: LucideIcon;
  busy?: boolean;
}

export function Button({
  variant = "secondary",
  size = "md",
  icon: Icon,
  busy = false,
  disabled,
  className = "",
  children,
  type = "button",
  ...rest
}: ButtonProps) {
  const sizing = size === "sm" ? "h-8 gap-1.5 px-2.5 text-[13px]" : "h-9 gap-2 px-3.5 text-sm";
  return (
    <button
      type={type}
      disabled={disabled === true || busy}
      aria-busy={busy || undefined}
      className={`focus-ring inline-flex shrink-0 cursor-default items-center justify-center rounded-lg font-medium whitespace-nowrap transition-[background-color,color,border-color,box-shadow,opacity] duration-150 select-none disabled:pointer-events-none disabled:opacity-45 ${sizing} ${BUTTON_VARIANTS[variant]} ${className}`}
      {...rest}
    >
      {busy ? (
        <LoaderCircle className="size-4 animate-spin" aria-hidden />
      ) : (
        Icon && <Icon className="size-4 shrink-0" strokeWidth={1.9} aria-hidden />
      )}
      {children}
    </button>
  );
}

// ---------------------------------------------------------------------------
// Badges and dots

export type Tone = "success" | "warning" | "danger" | "info" | "accent" | "neutral";

const BADGE_TONES: Record<Tone, string> = {
  success: "bg-success-soft text-success ring-success-line",
  warning: "bg-warning-soft text-warning ring-warning-line",
  danger: "bg-danger-soft text-danger ring-danger-line",
  info: "bg-info-soft text-info ring-info-line",
  accent: "bg-accent-soft text-accent-text ring-accent-line",
  neutral: "bg-surface-2 text-fg-muted ring-line-strong",
};

export const DOT_TONES: Record<Tone, string> = {
  success: "bg-success-solid",
  warning: "bg-warning-solid",
  danger: "bg-danger-solid",
  info: "bg-info-solid",
  accent: "bg-accent",
  neutral: "bg-neutral-solid",
};

export function StatusDot({ tone, pulse = false }: { tone: Tone; pulse?: boolean }) {
  return (
    <span className="relative inline-flex size-2 shrink-0" aria-hidden>
      {pulse && (
        <span className={`absolute inset-0 animate-ping rounded-full opacity-50 ${DOT_TONES[tone]}`} />
      )}
      <span className={`relative size-2 rounded-full ${DOT_TONES[tone]}`} />
    </span>
  );
}

export function Badge({ tone, dot = false, children }: { tone: Tone; dot?: boolean; children: ReactNode }) {
  return (
    <span
      className={`inline-flex h-5.5 items-center gap-1.5 rounded-full px-2 text-xs leading-none font-medium whitespace-nowrap ring-1 ring-inset ${BADGE_TONES[tone]}`}
    >
      {dot && <span className={`size-1.5 shrink-0 rounded-full ${DOT_TONES[tone]}`} aria-hidden />}
      {children}
    </span>
  );
}

// ---------------------------------------------------------------------------
// Layout

export function PageHeader({
  title,
  description,
  actions,
}: {
  title: string;
  description?: string;
  actions?: ReactNode;
}) {
  return (
    <header className={`mb-6 flex min-h-9 justify-between gap-6 ${description ? "items-start" : "items-center"}`}>
      <div className="min-w-0">
        <h1 className="text-[22px] leading-7 font-semibold tracking-[-0.01em] text-fg">{title}</h1>
        {description && <p className="mt-1 max-w-2xl text-sm leading-5 text-fg-muted">{description}</p>}
      </div>
      {actions && <div className="flex shrink-0 items-center gap-2">{actions}</div>}
    </header>
  );
}

export function Card({ className = "", children }: { className?: string; children: ReactNode }) {
  return <div className={`rounded-xl border border-line bg-surface elevation-card ${className}`}>{children}</div>;
}

export function Section({
  title,
  description,
  actions,
  children,
}: {
  title: string;
  description?: string;
  actions?: ReactNode;
  children: ReactNode;
}) {
  const id = useId();
  return (
    <section aria-labelledby={id} className="mb-8 last:mb-0">
      <div className="mb-3 flex min-h-8 items-center justify-between gap-4">
        <div className="min-w-0">
          <h2 id={id} className="text-[15px] leading-6 font-semibold text-fg">
            {title}
          </h2>
          {description && <p className="mt-0.5 text-sm text-fg-muted">{description}</p>}
        </div>
        {actions && <div className="flex shrink-0 items-center gap-2">{actions}</div>}
      </div>
      {children}
    </section>
  );
}

export function EmptyState({
  icon: Icon,
  title,
  text,
  action,
}: {
  icon: LucideIcon;
  title: string;
  text?: string;
  action?: ReactNode;
}) {
  return (
    <div className="flex flex-col items-center rounded-xl border border-dashed border-line-strong bg-surface/40 px-6 py-12 text-center">
      <span className="mb-4 flex size-11 items-center justify-center rounded-xl border border-line bg-surface text-fg-subtle elevation-card">
        <Icon className="size-5" strokeWidth={1.75} aria-hidden />
      </span>
      <p className="text-sm font-medium text-fg">{title}</p>
      {text && <p className="mt-1 max-w-sm text-sm leading-5 text-fg-muted">{text}</p>}
      {action && <div className="mt-5">{action}</div>}
    </div>
  );
}

export function Spinner({ label }: { label: string }) {
  return (
    <div role="status" className="flex items-center gap-2 py-8 text-sm text-fg-muted">
      <LoaderCircle className="size-4 animate-spin" aria-hidden />
      {label}
    </div>
  );
}

/** Placeholder block shaped like the content that is loading. */
export function Skeleton({ className = "" }: { className?: string }) {
  return <span aria-hidden className={`block animate-pulse rounded-md bg-surface-3 ${className}`} />;
}

/** Announces loading to assistive tech while skeletons hold the layout. */
export function LoadingRegion({ children }: { children: ReactNode }) {
  return (
    <div role="status" aria-busy="true">
      <span className="sr-only">{t("loading")}</span>
      {children}
    </div>
  );
}

// ---------------------------------------------------------------------------
// Errors

/** Inline, translated error. `detail` adds the agent's English message. */
export function ErrorMessage({
  error,
  detail = false,
  className = "",
}: {
  error: IpcError | null;
  detail?: boolean;
  className?: string;
}) {
  if (!error) return null;
  const text = errorText(error.code, error.message);
  return (
    <div role="alert" className={`flex gap-2 text-sm text-danger ${className}`}>
      <CircleAlert className="mt-0.5 size-4 shrink-0" strokeWidth={1.9} aria-hidden />
      <div className="min-w-0">
        <p className="leading-5">{text}</p>
        {detail && error.message && error.message !== text && (
          <p className="mt-0.5 text-xs break-words text-fg-muted">{t("errorDetail", { message: error.message })}</p>
        )}
      </div>
    </div>
  );
}

/** Shown in place of content whose initial load failed. */
export function LoadError({ error }: { error: IpcError }) {
  return (
    <div className="rounded-xl border border-danger-line bg-danger-soft px-4 py-3.5">
      <p className="mb-1.5 text-sm font-medium text-fg">{t("loadFailed")}</p>
      <ErrorMessage error={error} detail />
    </div>
  );
}

// ---------------------------------------------------------------------------
// Form controls

export const INPUT_CLASS =
  "block h-9 w-full rounded-lg border border-line-strong bg-surface px-3 text-sm text-fg elevation-card transition-[border-color,box-shadow] duration-150 placeholder:text-fg-subtle hover:border-fg-subtle/50 focus:border-accent focus:ring-3 focus:ring-accent/20 focus:outline-none disabled:opacity-50 aria-invalid:border-danger-solid aria-invalid:ring-danger-solid/20 dark:bg-well";

export function Field({
  label,
  hint,
  error,
  children,
}: {
  label: string;
  hint?: string;
  error?: string | null;
  children: (control: { id: string; "aria-describedby"?: string; "aria-invalid"?: true }) => ReactNode;
}) {
  const id = useId();
  const hintId = `${id}-hint`;
  const errorId = `${id}-error`;
  const describedBy = [hint ? hintId : null, error ? errorId : null].filter(Boolean).join(" ");
  return (
    <div className="flex flex-col gap-1.5">
      <label htmlFor={id} className="text-[13px] font-medium text-fg">
        {label}
      </label>
      {children({
        id,
        ...(describedBy ? { "aria-describedby": describedBy } : {}),
        ...(error ? { "aria-invalid": true as const } : {}),
      })}
      {/* Validated fields reserve the line so errors never shift the layout. */}
      {(hint !== undefined || error !== undefined) && (
        <p
          id={error ? errorId : hintId}
          className={`min-h-4 text-xs leading-4 ${error ? "text-danger" : "text-fg-subtle"}`}
        >
          {error ?? hint}
        </p>
      )}
    </div>
  );
}

export interface SelectOption<V extends string> {
  value: V;
  label: string;
  /** Language of the label, e.g. a language shown by its own name. */
  lang?: string;
}

/** Gap between the field and its list. */
const LIST_GAP = 4;
/** Minimum distance between the list and the window edges. */
const LIST_MARGIN = 8;
const LIST_MAX_HEIGHT = 288;
/** The list's inner padding (`p-1`). */
const LIST_PADDING = 4;
/** Keys typed within this many ms extend the typeahead search. */
const TYPEAHEAD_MS = 500;
const PAGE_STEP = 10;

/**
 * Select-only combobox (WAI-ARIA pattern) styled like the inputs: the list is
 * a themed popover instead of the system menu. Focus stays on the field; the
 * active option is announced through `aria-activedescendant`. The list is
 * portaled to the body, or into the open modal dialog holding the field (the
 * top layer, where the rest of the page is inert), so no container clips it.
 */
export function Select<V extends string>({
  value,
  options,
  onChange,
  id,
  className = "",
  disabled = false,
  "aria-label": ariaLabel,
  "aria-labelledby": labelledBy,
  "aria-describedby": describedBy,
  "aria-invalid": invalid,
}: {
  value: V;
  options: readonly SelectOption<V>[];
  onChange: (value: V) => void;
  id?: string;
  className?: string;
  disabled?: boolean;
  "aria-label"?: string;
  "aria-labelledby"?: string;
  "aria-describedby"?: string;
  "aria-invalid"?: boolean;
}) {
  const listId = useId();
  const trigger = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const typeahead = useRef({ text: "", at: Number.NEGATIVE_INFINITY });
  // Set while open: where the list is portaled, and its name when the field
  // is named by a <label> (which cannot name the list too).
  const [popup, setPopup] = useState<{ host: HTMLElement; label: string | undefined } | null>(null);
  const [active, setActive] = useState(0);
  if (disabled && popup) setPopup(null);

  const open = popup !== null;
  const selectedIndex = options.findIndex((option) => option.value === value);
  const selected = options[selectedIndex];
  const last = options.length - 1;

  useLayoutEffect(() => {
    const button = trigger.current;
    const listbox = list.current;
    if (!popup || !button || !listbox) return;

    // Below the field; above when it fits better there. Fixed to the viewport
    // and re-placed on any scroll or resize.
    const place = () => {
      const rect = button.getBoundingClientRect();
      const below = window.innerHeight - rect.bottom - LIST_GAP - LIST_MARGIN;
      const above = rect.top - LIST_GAP - LIST_MARGIN;
      const natural = Math.min(
        listbox.scrollHeight + listbox.offsetHeight - listbox.clientHeight,
        LIST_MAX_HEIGHT,
      );
      const flip = natural > below && above > below;
      const style = listbox.style;
      style.minWidth = `${String(rect.width)}px`;
      style.maxHeight = `${String(Math.max(0, Math.min(natural, flip ? above : below)))}px`;
      style.top = flip ? "" : `${String(rect.bottom + LIST_GAP)}px`;
      style.bottom = flip ? `${String(window.innerHeight - rect.top + LIST_GAP)}px` : "";
      style.transformOrigin = flip ? "bottom" : "top";
      const left = Math.min(rect.left, window.innerWidth - LIST_MARGIN - listbox.offsetWidth);
      style.left = `${String(Math.max(LIST_MARGIN, left))}px`;
    };
    place();

    // Open with the selected option centered.
    const current = listbox.querySelector<HTMLElement>('[aria-selected="true"]');
    if (current) listbox.scrollTop = current.offsetTop - (listbox.clientHeight - current.offsetHeight) / 2;

    const onScroll = (event: Event) => {
      if (event.target !== listbox) place();
    };
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target;
      if (target instanceof Node && !button.contains(target) && !listbox.contains(target)) setPopup(null);
    };
    window.addEventListener("scroll", onScroll, true);
    window.addEventListener("resize", place);
    document.addEventListener("pointerdown", onPointerDown, true);
    return () => {
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", place);
      document.removeEventListener("pointerdown", onPointerDown, true);
    };
  }, [popup]);

  const show = (index: number) => {
    const button = trigger.current;
    if (!button || disabled || options.length === 0) return;
    setActive(Math.min(Math.max(index, 0), last));
    const host = button.closest<HTMLElement>("dialog[open]") ?? document.body;
    const named = ariaLabel !== undefined || labelledBy !== undefined;
    const label = named ? undefined : (button.labels[0]?.textContent ?? undefined);
    setPopup({ host, label });
  };

  const choose = (index: number) => {
    const option = options[index];
    setPopup(null);
    trigger.current?.focus();
    if (option && option.value !== value) onChange(option.value);
  };

  /** Scrolls the list just enough to show the option. */
  const reveal = (index: number) => {
    const listbox = list.current;
    const item = listbox?.children[index];
    if (!listbox || !(item instanceof HTMLElement)) return;
    if (item.offsetTop - LIST_PADDING < listbox.scrollTop) {
      listbox.scrollTop = item.offsetTop - LIST_PADDING;
    } else if (item.offsetTop + item.offsetHeight + LIST_PADDING > listbox.scrollTop + listbox.clientHeight) {
      listbox.scrollTop = item.offsetTop + item.offsetHeight + LIST_PADDING - listbox.clientHeight;
    }
  };

  const move = (index: number) => {
    const next = Math.min(Math.max(index, 0), last);
    setActive(next);
    reveal(next);
  };

  /** Index of the next option starting with the typed text, or -1. */
  const search = (char: string, timeStamp: number, from: number): number => {
    const state = typeahead.current;
    state.text = timeStamp - state.at > TYPEAHEAD_MS ? char : state.text + char;
    state.at = timeStamp;
    const text = state.text.toLocaleLowerCase();
    // Repeating one letter cycles through the options starting with it.
    const first = text.charAt(0);
    const cycling = text === first.repeat(text.length);
    const query = cycling ? first : text;
    const start = cycling ? from + 1 : from;
    for (let i = 0; i < options.length; i++) {
      const index = (start + i) % options.length;
      if (options[index]?.label.toLocaleLowerCase().startsWith(query)) return index;
    }
    return -1;
  };

  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    const { key } = event;
    const printable = key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey;
    const from = Math.max(selectedIndex, 0);
    if (!open) {
      if (key === "ArrowDown" || key === "ArrowUp" || key === "Enter" || key === " ") show(from);
      else if (key === "Home") show(0);
      else if (key === "End") show(last);
      else if (printable) {
        const match = search(key, event.timeStamp, from);
        show(match === -1 ? from : match);
      } else return;
      event.preventDefault();
      return;
    }
    const typing = event.timeStamp - typeahead.current.at <= TYPEAHEAD_MS;
    switch (key) {
      case "ArrowDown":
        move(active + 1);
        break;
      case "ArrowUp":
        if (event.altKey) choose(active);
        else move(active - 1);
        break;
      case "Home":
        move(0);
        break;
      case "End":
        move(last);
        break;
      case "PageDown":
        move(active + PAGE_STEP);
        break;
      case "PageUp":
        move(active - PAGE_STEP);
        break;
      case "Enter":
        choose(active);
        break;
      case "Escape":
        // Keep Esc from also closing a surrounding dialog or overlay.
        event.stopPropagation();
        setPopup(null);
        break;
      case "Tab":
        setPopup(null);
        return;
      default: {
        if (key === " " && !typing) {
          choose(active);
          break;
        }
        if (!printable) return;
        const match = search(key, event.timeStamp, active);
        if (match !== -1) move(match);
      }
    }
    event.preventDefault();
  };

  return (
    <span className={`relative block ${className}`}>
      <button
        ref={trigger}
        type="button"
        id={id}
        role="combobox"
        aria-expanded={open}
        aria-controls={open ? listId : undefined}
        aria-activedescendant={open ? `${listId}-${String(active)}` : undefined}
        aria-label={ariaLabel}
        aria-labelledby={labelledBy}
        aria-describedby={describedBy}
        aria-invalid={invalid}
        disabled={disabled}
        onMouseDown={(event) => {
          if (event.button !== 0) return;
          // Like the system control: opens on press, focus stays on the field.
          event.preventDefault();
          event.currentTarget.focus();
          if (open) setPopup(null);
          else show(selectedIndex);
        }}
        onKeyDown={onKeyDown}
        onBlur={() => {
          setPopup(null);
        }}
        className={`${INPUT_CLASS} cursor-default pr-9 text-left`}
      >
        <span className="block truncate" lang={selected?.lang}>
          {selected?.label}
        </span>
      </button>
      <ChevronDown
        className="pointer-events-none absolute top-1/2 right-3 size-4 -translate-y-1/2 text-fg-subtle"
        aria-hidden
      />
      {popup &&
        createPortal(
          <div
            ref={list}
            id={listId}
            role="listbox"
            tabIndex={-1}
            aria-label={ariaLabel ?? popup.label}
            aria-labelledby={labelledBy}
            // Clicks and scrollbar drags must not take focus from the field.
            onMouseDown={(event) => {
              event.preventDefault();
            }}
            className="fixed z-50 flex w-max max-w-[calc(100vw-1rem)] animate-popover-in flex-col overflow-y-auto overscroll-contain rounded-xl border border-line bg-overlay p-1 text-fg elevation-pop outline-none"
          >
            {options.map((option, index) => {
              const isSelected = index === selectedIndex;
              return (
                <div
                  key={option.value}
                  id={`${listId}-${String(index)}`}
                  role="option"
                  aria-selected={isSelected}
                  lang={option.lang}
                  onPointerMove={() => {
                    if (index !== active) setActive(index);
                  }}
                  onClick={() => {
                    choose(index);
                  }}
                  className={`flex h-8 shrink-0 cursor-default items-center gap-3 rounded-lg pr-2 pl-2.5 text-sm select-none ${
                    index === active ? "bg-surface-3/70 dark:bg-surface-3" : ""
                  }`}
                >
                  <span className="min-w-0 flex-1 truncate">{option.label}</span>
                  <Check
                    className={`size-4 shrink-0 text-accent dark:text-accent-text ${isSelected ? "" : "invisible"}`}
                    strokeWidth={2.2}
                    aria-hidden
                  />
                </div>
              );
            })}
          </div>,
          popup.host,
        )}
    </span>
  );
}

export function Switch({
  checked,
  onChange,
  disabled = false,
  labelledBy,
  describedBy,
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
  labelledBy: string;
  describedBy?: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-labelledby={labelledBy}
      aria-describedby={describedBy}
      disabled={disabled}
      onClick={() => {
        onChange(!checked);
      }}
      className={`focus-ring relative inline-flex h-6 w-10.5 shrink-0 cursor-default items-center rounded-full p-0.5 ring-1 transition-colors duration-200 ring-inset disabled:opacity-50 ${
        checked ? "bg-accent ring-transparent" : "bg-surface-3 ring-line-strong"
      }`}
    >
      <span
        aria-hidden
        className={`size-5 rounded-full bg-[#fdfdfe] shadow-[0_1px_2px_rgb(0_0_0/0.2),0_1px_1px_rgb(0_0_0/0.06)] transition-transform duration-200 ease-[cubic-bezier(0.2,0.8,0.2,1)] ${
          checked ? "translate-x-4.5" : "translate-x-0"
        }`}
      />
    </button>
  );
}

export interface SegmentOption<V extends string> {
  value: V;
  label: string;
  icon?: LucideIcon;
}

/**
 * Single-choice control (`radiogroup`). Arrow keys move and select, Tab enters
 * at the checked option. `compact` shows icons only, labels stay accessible.
 */
export function SegmentedControl<V extends string>({
  label,
  value,
  options,
  onChange,
  compact = false,
}: {
  label: string;
  value: V;
  options: readonly SegmentOption<V>[];
  onChange: (value: V) => void;
  compact?: boolean;
}) {
  const group = useRef<HTMLDivElement>(null);

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const step =
      event.key === "ArrowRight" || event.key === "ArrowDown"
        ? 1
        : event.key === "ArrowLeft" || event.key === "ArrowUp"
          ? -1
          : 0;
    if (step === 0) return;
    event.preventDefault();
    const index = options.findIndex((o) => o.value === value);
    const next = options[(index + step + options.length) % options.length];
    if (!next) return;
    onChange(next.value);
    group.current?.querySelector<HTMLElement>(`[data-value="${next.value}"]`)?.focus();
  };

  return (
    <div
      ref={group}
      role="radiogroup"
      aria-label={label}
      onKeyDown={onKeyDown}
      className="inline-flex rounded-lg border border-line bg-surface-2 p-0.5"
    >
      {options.map(({ value: option, label: optionLabel, icon: Icon }) => {
        const checked = option === value;
        return (
          <button
            key={option}
            type="button"
            role="radio"
            aria-checked={checked}
            aria-label={compact ? optionLabel : undefined}
            title={compact ? optionLabel : undefined}
            data-value={option}
            tabIndex={checked ? 0 : -1}
            onClick={() => {
              onChange(option);
            }}
            className={`focus-ring inline-flex cursor-default items-center justify-center gap-1.5 rounded-md text-[13px] font-medium transition-[background-color,color,box-shadow] duration-150 ${
              compact ? "size-7" : "h-7 px-3"
            } ${checked ? "bg-surface text-fg elevation-raised dark:bg-surface-3" : "text-fg-muted hover:text-fg"}`}
          >
            {Icon && <Icon className="size-3.5" strokeWidth={2} aria-hidden />}
            {!compact && optionLabel}
          </button>
        );
      })}
    </div>
  );
}

// ---------------------------------------------------------------------------
// Dialogs

type DialogTone = "accent" | "danger" | "warning";

const DIALOG_ICON_TONES: Record<DialogTone, string> = {
  accent: "bg-accent-soft text-accent-text ring-accent-line",
  danger: "bg-danger-soft text-danger ring-danger-line",
  warning: "bg-warning-soft text-warning ring-warning-line",
};

/**
 * Modal dialog on the native `<dialog>`: `showModal()` makes the rest of the
 * page inert (focus stays inside) and Esc requests close. Content mounts only
 * while open, so forms start fresh each time. Focus returns to the element
 * that had it before opening.
 */
export function Dialog({
  open,
  onClose,
  title,
  description,
  icon: Icon,
  tone = "accent",
  size = "md",
  dismissible = true,
  children,
  footer,
}: {
  open: boolean;
  onClose: () => void;
  title: string;
  description?: ReactNode;
  icon?: LucideIcon;
  tone?: DialogTone;
  size?: "sm" | "md" | "lg";
  /** Esc and the close button call `onClose`. */
  dismissible?: boolean;
  children?: ReactNode;
  footer?: ReactNode;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const openRef = useRef(open);
  const titleId = useId();
  const descriptionId = useId();

  useEffect(() => {
    openRef.current = open;
    const dialog = ref.current;
    if (!dialog || !open) return;
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    if (!dialog.open) dialog.showModal();
    // Without a field or explicit target, focus the panel itself rather than
    // the close button, so opening by mouse shows no stray focus ring.
    const preferred =
      dialog.querySelector<HTMLElement>("[data-autofocus]") ??
      dialog.querySelector<HTMLElement>(
        'input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [role="combobox"]:not([disabled])',
      ) ??
      dialog.querySelector<HTMLElement>("[data-dialog-panel]");
    preferred?.focus();
    return () => {
      if (dialog.open) dialog.close();
      if (previous?.isConnected) previous.focus();
    };
  }, [open]);

  const width = size === "sm" ? "max-w-[25rem]" : size === "lg" ? "max-w-2xl" : "max-w-[30rem]";

  return (
    <dialog
      ref={ref}
      aria-labelledby={titleId}
      aria-describedby={description ? descriptionId : undefined}
      onCancel={(event) => {
        event.preventDefault();
        if (dismissible) onClose();
      }}
      onClose={() => {
        // The browser may force-close on repeated Esc; keep it in sync with `open`.
        const dialog = ref.current;
        if (!openRef.current || !dialog) return;
        if (dismissible) onClose();
        else dialog.showModal();
      }}
      className={`m-auto w-[calc(100vw-2rem)] ${width} max-h-[calc(100vh-2rem)] overflow-hidden rounded-2xl border border-line bg-overlay p-0 text-fg elevation-dialog backdrop:bg-scrim backdrop:backdrop-blur-[3px] open:animate-dialog-in backdrop:animate-fade-in`}
    >
      {open && (
        <div data-dialog-panel tabIndex={-1} className="flex max-h-[calc(100vh-2rem)] flex-col outline-none">
          <div className="flex items-start gap-3.5 px-6 pt-5">
            {Icon && (
              <span
                className={`flex size-9 shrink-0 items-center justify-center rounded-full ring-1 ring-inset ${DIALOG_ICON_TONES[tone]}`}
              >
                <Icon className="size-[18px]" strokeWidth={1.9} aria-hidden />
              </span>
            )}
            <div className="min-w-0 flex-1 pt-0.5">
              <h2 id={titleId} className="text-base leading-6 font-semibold text-fg">
                {title}
              </h2>
              {description && (
                <div id={descriptionId} className="mt-1 text-sm leading-5 text-fg-muted">
                  {description}
                </div>
              )}
            </div>
            {dismissible && (
              <button
                type="button"
                onClick={onClose}
                aria-label={t("close")}
                className="focus-ring -mt-0.5 -mr-2 cursor-default rounded-md p-1.5 text-fg-subtle transition-colors duration-150 hover:bg-surface-2 hover:text-fg"
              >
                <X className="size-4" aria-hidden />
              </button>
            )}
          </div>
          {children ? <div className="min-h-0 overflow-y-auto px-6 pt-5 pb-6">{children}</div> : <div className="pb-5" />}
          {footer && (
            <div className="flex items-center justify-end gap-2 border-t border-line bg-well px-6 py-3.5">
              {footer}
            </div>
          )}
        </div>
      )}
    </dialog>
  );
}

/** Confirmation for destructive actions. Focus starts on Cancel. */
export function ConfirmDialog({
  open,
  title,
  message,
  confirmLabel,
  icon,
  onConfirm,
  onClose,
}: {
  open: boolean;
  title: string;
  message: ReactNode;
  confirmLabel: string;
  icon?: LucideIcon;
  onConfirm: () => Promise<unknown>;
  onClose: () => void;
}) {
  const action = useAction(onConfirm);
  const { reset } = action;

  useEffect(() => {
    if (open) reset();
  }, [open, reset]);

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={title}
      description={message}
      {...(icon ? { icon } : {})}
      tone="danger"
      size="sm"
      dismissible={!action.busy}
      footer={
        <>
          <Button data-autofocus onClick={onClose} disabled={action.busy}>
            {t("cancel")}
          </Button>
          <Button
            variant="danger"
            busy={action.busy}
            onClick={() => {
              void action.run().then((ok) => {
                if (ok) onClose();
              });
            }}
          >
            {confirmLabel}
          </Button>
        </>
      }
    >
      {action.error && <ErrorMessage error={action.error} detail />}
    </Dialog>
  );
}
