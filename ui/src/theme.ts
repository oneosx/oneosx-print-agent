// Theme preference shared by the desktop window and the phone page.
// "system" follows prefers-color-scheme; the choice is kept per browser
// profile in localStorage. CSS uses a class-based `dark` variant, so this
// module is the only place that decides whether `.dark` is on <html>.

export type ThemePreference = "system" | "light" | "dark";
export type Theme = "light" | "dark";

const STORAGE_KEY = "oneosx.theme";
const media = window.matchMedia("(prefers-color-scheme: dark)");
const listeners = new Set<(theme: Theme) => void>();

export function getThemePreference(): ThemePreference {
  let stored: string | null = null;
  try {
    stored = localStorage.getItem(STORAGE_KEY);
  } catch {
    // Storage can be unavailable (private mode); fall back to the system.
  }
  return stored === "light" || stored === "dark" ? stored : "system";
}

export function resolvedTheme(preference = getThemePreference()): Theme {
  if (preference !== "system") return preference;
  return media.matches ? "dark" : "light";
}

export function setThemePreference(preference: ThemePreference): void {
  try {
    if (preference === "system") localStorage.removeItem(STORAGE_KEY);
    else localStorage.setItem(STORAGE_KEY, preference);
  } catch {
    // Not persisted; still applied for this session.
  }
  apply(preference);
}

/** Called with the effective theme whenever it changes. Returns unsubscribe. */
export function onThemeChange(listener: (theme: Theme) => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function apply(preference = getThemePreference()): void {
  const theme = resolvedTheme(preference);
  const root = document.documentElement;
  root.classList.toggle("dark", theme === "dark");
  root.style.colorScheme = theme;
  for (const listener of listeners) listener(theme);
}

/** Applies the stored preference and tracks system changes. Call once per page, before rendering. */
export function initTheme(): void {
  apply();
  media.addEventListener("change", () => {
    if (getThemePreference() === "system") apply("system");
  });
}
