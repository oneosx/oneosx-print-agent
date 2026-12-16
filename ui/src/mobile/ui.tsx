// Small presentational building blocks of the phone page.

import { getThemePreference, setThemePreference, type ThemePreference } from "../theme";
import { CircleAlert, Monitor, Moon, Printer, Sun, X, type LucideIcon } from "lucide-react";
import { useState, type ReactNode } from "react";

import { t } from "../i18n/mobile";
import { segment, segmentTrack, toneBanner, type Tone } from "./styles";

/** App mark: the accent tile with a printer glyph. */
export function BrandMark({ size = "md" }: { size?: "md" | "lg" }) {
  const box = size === "lg" ? "size-16 rounded-[20px]" : "size-9 rounded-[11px]";
  const icon = size === "lg" ? "size-8" : "size-[18px]";
  return (
    <span
      aria-hidden
      className={`inline-flex shrink-0 items-center justify-center bg-linear-to-b from-[#3b82f6] to-[#1d4ed8] text-white shadow-accent ${box}`}
    >
      <Printer className={icon} strokeWidth={2} />
    </span>
  );
}

/** One-line message with an optional dismiss button. */
export function Banner({
  tone,
  icon: Icon = CircleAlert,
  onDismiss,
  children,
}: {
  tone: Tone;
  icon?: LucideIcon;
  onDismiss?: () => void;
  children: ReactNode;
}) {
  return (
    <div
      role={tone === "danger" || tone === "warning" ? "alert" : "status"}
      className={`flex items-start gap-2.5 rounded-xl border px-3.5 py-3 text-[15px] leading-snug motion-safe:animate-fade-in ${toneBanner[tone]}`}
    >
      <Icon aria-hidden className="mt-px size-[18px] shrink-0" />
      <p className="min-w-0 flex-1">{children}</p>
      {onDismiss && (
        <button
          type="button"
          aria-label={t("dismiss")}
          onClick={onDismiss}
          className="-my-1.5 -mr-2 inline-flex size-8 shrink-0 items-center justify-center rounded-lg opacity-70 transition active:opacity-100 focus-visible:outline-2 focus-visible:outline-accent"
        >
          <X aria-hidden className="size-4" />
        </button>
      )}
    </div>
  );
}

/** Centered icon, title and one-line hint for empty lists. */
export function EmptyState({ icon: Icon, title, hint }: { icon: LucideIcon; title: string; hint: string }) {
  return (
    <div className="flex flex-col items-center px-6 pt-4 pb-7 text-center">
      <span className="mb-3 inline-flex size-12 items-center justify-center rounded-2xl bg-sunken text-fg-subtle ring-1 ring-line">
        <Icon aria-hidden className="size-6" strokeWidth={1.75} />
      </span>
      <p className="text-[15px] font-semibold text-fg">{title}</p>
      <p className="mt-1 text-sm text-fg-muted">{hint}</p>
    </div>
  );
}

const THEME_OPTIONS: readonly { value: ThemePreference; icon: LucideIcon; label: "themeSystem" | "themeLight" | "themeDark" }[] =
  [
    { value: "system", icon: Monitor, label: "themeSystem" },
    { value: "light", icon: Sun, label: "themeLight" },
    { value: "dark", icon: Moon, label: "themeDark" },
  ];

/** System / Light / Dark segmented control. */
export function ThemeControl() {
  const [preference, setPreference] = useState(getThemePreference);
  return (
    <div role="radiogroup" aria-label={t("appearance")} className={`${segmentTrack} grid-cols-3`}>
      {THEME_OPTIONS.map(({ value, icon: Icon, label }) => (
        <button
          key={value}
          type="button"
          role="radio"
          aria-checked={preference === value}
          className={`${segment(preference === value)} min-h-14 flex-col gap-1 py-1.5 text-[13px] whitespace-nowrap`}
          onClick={() => {
            setThemePreference(value);
            setPreference(value);
          }}
        >
          <Icon aria-hidden className="size-[18px]" />
          {t(label)}
        </button>
      ))}
    </div>
  );
}
