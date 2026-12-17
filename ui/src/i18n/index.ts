// The only place that decides the UI language, shared by the desktop window
// and the phone page. Catalogs live in `locales/<tag>/<surface>.ts`; zh-CN
// defines the keys and every other language must define all of them.
// `initI18n` must finish before any module that calls `t()` at load time is
// evaluated, so the entry files import the app lazily after it.

/** Supported languages in menu order, with their native names. */
export const LANGUAGES = [
  { tag: "zh-CN", name: "简体中文" },
  { tag: "zh-TW", name: "繁體中文" },
  { tag: "en", name: "English" },
  { tag: "ja", name: "日本語" },
  { tag: "ko", name: "한국어" },
  { tag: "es", name: "Español" },
  { tag: "fr", name: "Français" },
  { tag: "de", name: "Deutsch" },
  { tag: "pt-BR", name: "Português (Brasil)" },
  { tag: "ru", name: "Русский" },
  { tag: "vi", name: "Tiếng Việt" },
  { tag: "id", name: "Bahasa Indonesia" },
] as const;

export type Lang = (typeof LANGUAGES)[number]["tag"];

/** The language in use; set once by `initI18n`. */
export let lang: Lang = "en";

export type Surface = "desktop" | "mobile" | "errors" | "designer";

export type Params = Record<string, string | number>;

type Catalog = Readonly<Record<string, string>>;

const FALLBACK: Lang = "en";

// One lazy chunk per language per surface.
const loaders = import.meta.glob<{ default: Catalog }>("./locales/*/*.ts");
const catalogs: Partial<Record<Surface, Catalog>> = {};

export function isLang(value: unknown): value is Lang {
  return LANGUAGES.some((language) => language.tag === value);
}

export function languageName(tag: Lang): string {
  return LANGUAGES.find((language) => language.tag === tag)?.name ?? tag;
}

// The phone page and the server's admin page keep their preference per
// browser profile; the desktop window keeps it in the agent config
// (`get_settings`).
const STORAGE_KEY = "oneosx.language";

/** The browser's stored preference (phone page, server admin page); `null` follows the browser. */
export function getStoredLanguage(): Lang | null {
  try {
    const stored = localStorage.getItem(STORAGE_KEY);
    return isLang(stored) ? stored : null;
  } catch {
    // Storage can be unavailable (private mode); follow the browser.
    return null;
  }
}

export function setStoredLanguage(preference: Lang | null): void {
  try {
    if (preference) localStorage.setItem(STORAGE_KEY, preference);
    else localStorage.removeItem(STORAGE_KEY);
  } catch {
    // Not persisted; the reload falls back to the browser language.
  }
}

/** `preference` wins; else the first supported entry of `languages`; else English. */
export function resolveLanguage(preference: Lang | null, languages: readonly string[] = navigator.languages): Lang {
  if (preference) return preference;
  for (const tag of languages) {
    const match = matchLanguage(tag);
    if (match) return match;
  }
  return FALLBACK;
}

/** Maps a BCP 47 tag (any case, `-` or `_`) to a supported language. */
function matchLanguage(tag: string): Lang | null {
  const [primary = "", ...rest] = tag.toLowerCase().split(/[-_]/);
  switch (primary) {
    case "zh":
      // A script subtag decides; else Taiwan, Hong Kong and Macau use
      // Traditional characters.
      if (rest.includes("hant")) return "zh-TW";
      if (rest.includes("hans")) return "zh-CN";
      return rest.some((subtag) => subtag === "tw" || subtag === "hk" || subtag === "mo") ? "zh-TW" : "zh-CN";
    case "pt":
      return "pt-BR";
    default:
      return LANGUAGES.find((language) => language.tag === primary)?.tag ?? null;
  }
}

/** Resolves the language and loads its catalogs for `surfaces`. */
export async function initI18n(preference: Lang | null, surfaces: readonly Surface[]): Promise<void> {
  lang = resolveLanguage(preference);
  document.documentElement.lang = lang;
  await loadSurfaces(surfaces);
}

/**
 * Loads more catalogs in the language `initI18n` chose, for pages loaded
 * lazily (the template designer loads `designer` before its first `t()`).
 */
export async function loadSurfaces(surfaces: readonly Surface[]): Promise<void> {
  await Promise.all(
    surfaces.map(async (surface) => {
      const load = loaders[`./locales/${lang}/${surface}.ts`];
      // Every language in LANGUAGES ships every surface; a gap is a build bug.
      if (!load) throw new Error(`missing catalog locales/${lang}/${surface}.ts`);
      catalogs[surface] ??= (await load()).default;
    }),
  );
}

/** The loaded catalog of `surface`; empty before `initI18n` loaded it. */
export function catalog(surface: Surface): Catalog {
  return catalogs[surface] ?? {};
}

/** `t()` of a surface; the wrappers narrow `key` to the surface's keys. */
export type Translate<K extends string> = (key: K, params?: Params) => string;

/** Builds `t()` over the catalog of `surface`, looked up at call time. */
export function createT(surface: Surface): Translate<string> {
  return (key, params = {}) =>
    // Unknown keys (e.g. an enum value from a newer agent) show as-is
    // instead of breaking the page.
    (catalog(surface)[key] ?? key).replace(/\{(\w+)\}/g, (match, name: string) =>
      name in params ? String(params[name]) : match,
    );
}
