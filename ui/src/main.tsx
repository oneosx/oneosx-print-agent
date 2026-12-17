import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { getSettings } from "./api";
import { initI18n } from "./i18n";
import { t } from "./i18n/desktop";
import { getThemePreference, initTheme } from "./theme";
import "./index.css";

initTheme();

// The language must be known before any module that calls `t()` at load
// time is evaluated, so the app is imported only afterwards.
const language = await getSettings().then(
  (settings) => settings.language,
  (reason: unknown) => {
    console.warn("cannot read the language setting", reason);
    return null;
  },
);
await initI18n(language, ["desktop", "errors"]);

const [{ App }, { syncWindowTheme }] = await Promise.all([import("./desktop/App"), import("./desktop/theme")]);

syncWindowTheme(getThemePreference());
document.title = t("appName");

const root = document.getElementById("root");
if (!root) throw new Error("missing #root element");

createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
