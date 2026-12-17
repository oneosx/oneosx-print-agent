// User-facing text of the phone page (`mobile.html`), in
// `locales/<tag>/mobile.ts`. Error codes are translated in `errors.ts`. Keep
// text short and plain.

import { createT, type Translate } from "./index";
import type source from "./locales/zh-CN/mobile";

export type MobileMessageKey = keyof typeof source;
export type MobileMessages = Record<MobileMessageKey, string>;

export const t: Translate<MobileMessageKey> = createT("mobile");
