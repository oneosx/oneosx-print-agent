// Small presentational building blocks of the phone page.

import { getThemePreference, setThemePreference, type ThemePreference } from "../theme";
import { ChevronDown, CircleAlert, Languages, Monitor, Moon, Sun, X, type LucideIcon } from "lucide-react";
import { useState, type ReactNode } from "react";

import logoUrl from "../assets/logo.svg";
import { getStoredLanguage, isLang, LANGUAGES, languageName, resolveLanguage, setStoredLanguage } from "../i18n";
import { t } from "../i18n/mobile";
import { input, segment, segmentTrack, toneBanner, type Tone } from "./styles";

/** App logo, the same artwork as the app icon. */
export function BrandMark({ size = "md" }: { size?: "md" | "lg" }) {
  const box = size === "lg" ? "size-16 rounded-[20px]" : "size-9 rounded-[11px]";
  return (
    <img
      src={logoUrl}
      alt=""
      draggable={false}
      className={`shrink-0 shadow-accent select-none ${box}`}
    />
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

/** Language select; the page reloads in the chosen language. */
export function LanguageControl() {
  return (
    <div className="relative">
      <Languages
        aria-hidden
        className="pointer-events-none absolute top-1/2 left-3.5 size-[18px] -translate-y-1/2 text-fg-subtle"
      />
      <select
        aria-label={t("language")}
        className={`${input} min-h-11 appearance-none pr-10 pl-10 text-[15px]`}
        defaultValue={getStoredLanguage() ?? ""}
        onChange={(event) => {
          const value = event.target.value;
          setStoredLanguage(isLang(value) ? value : null);
          location.reload();
        }}
      >
        <option value="">{t("languageSystem", { language: languageName(resolveLanguage(null)) })}</option>
        {LANGUAGES.map(({ tag, name }) => (
          <option key={tag} value={tag} lang={tag}>
            {name}
          </option>
        ))}
      </select>
      <ChevronDown
        aria-hidden
        className="pointer-events-none absolute top-1/2 right-3.5 size-[18px] -translate-y-1/2 text-fg-subtle"
      />
    </div>
  );
}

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
