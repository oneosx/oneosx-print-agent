// User-facing text of the template designer (`ui/src/designer/`), in
// `locales/<tag>/designer.ts`. The designer is loaded lazily, so importing
// this module loads its catalog first. Keep text short and plain; Chinese
// buttons and menu items prefer 2 or 4 characters.

import { createT, loadSurfaces, type Translate } from "./index";
import type source from "./locales/zh-CN/designer";

export type DesignerMessageKey = keyof typeof source;
export type DesignerMessages = Record<DesignerMessageKey, string>;

await loadSurfaces(["designer"]);

export const t: Translate<DesignerMessageKey> = createT("designer");
