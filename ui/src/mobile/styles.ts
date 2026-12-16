// Tailwind class strings shared by the phone page components. Colors are the
// semantic tokens from `mobile.css`. Touch targets are at least 44 px; radii:
// cards 2xl, controls xl, pills full.

const focusRing =
  "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent";

/** Press feedback: a quick, subtle scale that stands in for haptics. */
export const pressable = `transition duration-150 ease-out motion-safe:active:scale-[0.97] ${focusRing}`;

export const buttonPrimary = `inline-flex min-h-12 items-center justify-center gap-2 rounded-xl bg-accent px-5 text-base font-semibold text-on-accent shadow-accent active:bg-accent-strong disabled:pointer-events-none disabled:opacity-50 ${pressable}`;

export const buttonSecondary = `inline-flex min-h-11 items-center justify-center gap-2 rounded-xl border border-line-strong bg-surface px-4 text-[15px] font-medium text-fg shadow-card active:bg-sunken disabled:pointer-events-none disabled:opacity-50 ${pressable}`;

export const card = "rounded-2xl border border-line bg-surface shadow-card";

export const cardHeader = "flex items-center justify-between gap-3 px-4 pt-4 pb-3";

export const cardTitle = "text-[13px] font-semibold tracking-wide text-fg-subtle uppercase";

export const fieldLabel = "mb-1.5 block text-sm font-medium text-fg-muted";

export const input = `block min-h-12 w-full rounded-xl border border-line-strong bg-surface px-3.5 text-base text-fg shadow-card transition duration-150 placeholder:text-fg-subtle/80 focus:border-accent focus:ring-4 focus:ring-accent/15 focus:outline-none dark:bg-sunken`;

/** Segmented control track and its options. */
export const segmentTrack = "grid gap-1 rounded-xl bg-sunken p-1";

export function segment(active: boolean): string {
  return `inline-flex min-h-10 items-center justify-center gap-1.5 rounded-[10px] px-2 text-[15px] font-medium transition duration-150 ${focusRing} ${
    active ? "bg-surface text-fg shadow-card dark:bg-raised dark:ring-1 dark:ring-line-strong" : "text-fg-muted active:text-fg"
  }`;
}

/** Selectable tile (label presets, printers). */
export function tile(active: boolean): string {
  return `rounded-xl border text-left ${pressable} ${
    active
      ? "border-accent bg-accent/[0.06] ring-1 ring-accent dark:bg-accent/10"
      : "border-line-strong bg-surface active:bg-sunken dark:bg-sunken/60"
  }`;
}

/** Pulsing placeholder block. */
export const skeleton = "bg-sunken motion-safe:animate-pulse";

export type Tone = "neutral" | "accent" | "success" | "warning" | "danger";

/** Soft tinted badge per tone. */
export const toneBadge: Record<Tone, string> = {
  neutral: "bg-sunken text-fg-muted ring-line-strong",
  accent: "bg-accent/10 text-accent-fg ring-accent/25",
  success: "bg-success-dot/12 text-success ring-success-dot/25",
  warning: "bg-warning-dot/12 text-warning ring-warning-dot/30",
  danger: "bg-danger-dot/10 text-danger ring-danger-dot/25",
};

/** Solid status dot per tone. */
export const toneDot: Record<Tone, string> = {
  neutral: "bg-fg-subtle",
  accent: "bg-accent",
  success: "bg-success-dot",
  warning: "bg-warning-dot",
  danger: "bg-danger-dot",
};

/** Text color per tone. */
export const toneText: Record<Tone, string> = {
  neutral: "text-fg-muted",
  accent: "text-accent-fg",
  success: "text-success",
  warning: "text-warning",
  danger: "text-danger",
};

/** Inline message banner per tone. */
export const toneBanner: Record<Tone, string> = {
  neutral: "border-line bg-sunken text-fg-muted",
  accent: "border-accent/20 bg-accent/[0.07] text-accent-fg",
  success: "border-success-dot/25 bg-success-dot/10 text-success",
  warning: "border-warning-dot/30 bg-warning-dot/10 text-warning",
  danger: "border-danger-dot/25 bg-danger-dot/[0.08] text-danger",
};
