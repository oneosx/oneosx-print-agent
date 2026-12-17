// User-facing text of the desktop window, in `locales/<tag>/desktop.ts`.
// Keep it short and plain; Chinese menu items and buttons prefer 2 or 4
// characters. Error codes are translated in `errors.ts`; native text (tray,
// dialogs, window title) lives in `src-tauri/src/i18n.rs`.

import { createT, type Translate } from "./index";
import type source from "./locales/zh-CN/desktop";

export type DesktopMessageKey = keyof typeof source;
export type DesktopMessages = Record<DesktopMessageKey, string>;

export const t: Translate<DesktopMessageKey> = createT("desktop");
