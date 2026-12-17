// Desktop binding of the shared theme module: React state for the
// preference, and the native title bar kept in the same theme.

import { getCurrentWindow } from "@tauri-apps/api/window";
import { Monitor, Moon, Sun, type LucideIcon } from "lucide-react";
import { useSyncExternalStore } from "react";

import { serverMode } from "../api";
import { t } from "../i18n/desktop";
import { getThemePreference, onThemeChange, setThemePreference, type ThemePreference } from "../theme";
import type { SegmentOption } from "./ui";

export const THEME_PREFERENCES: readonly ThemePreference[] = ["system", "light", "dark"];

export const THEME_ICONS: Record<ThemePreference, LucideIcon> = { system: Monitor, light: Sun, dark: Moon };

export const THEME_OPTIONS: readonly SegmentOption<ThemePreference>[] = THEME_PREFERENCES.map((value) => ({
  value,
  label: t(`theme.${value}`),
  icon: THEME_ICONS[value],
}));

/** Makes the native title bar follow the preference (`null` = follow the OS). No-op in a browser. */
export function syncWindowTheme(preference: ThemePreference): void {
  if (serverMode) return;
  getCurrentWindow()
    .setTheme(preference === "system" ? null : preference)
    .catch((reason: unknown) => {
      // Cosmetic only: the web content is already themed.
      console.warn("cannot set the window theme", reason);
    });
}

export function useThemePreference(): [ThemePreference, (preference: ThemePreference) => void] {
  const preference = useSyncExternalStore(onThemeChange, getThemePreference);
  return [
    preference,
    (next) => {
      setThemePreference(next);
      syncWindowTheme(next);
    },
  ];
}
