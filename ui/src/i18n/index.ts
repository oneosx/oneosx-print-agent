// Language detection and message lookup shared by the desktop window and the
// phone page. Each surface keeps its own catalog; error codes live in
// `errors.ts`.

export type Lang = "zh-CN" | "en";

export const lang: Lang = navigator.language.toLowerCase().startsWith("zh") ? "zh-CN" : "en";

export type Params = Record<string, string | number>;

/** Builds a typed `t()` over a catalog whose zh-CN entry defines the keys. */
export function createT<K extends string>(catalogs: Record<Lang, Record<K, string>>) {
  const catalog = catalogs[lang];
  return (key: K, params: Params = {}): string =>
    catalog[key].replace(/\{(\w+)\}/g, (match, name: string) =>
      name in params ? String(params[name]) : match,
    );
}
