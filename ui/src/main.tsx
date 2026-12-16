import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { App } from "./desktop/App";
import { syncWindowTheme } from "./desktop/theme";
import { lang } from "./i18n";
import { t } from "./i18n/desktop";
import { getThemePreference, initTheme } from "./theme";
import "./index.css";

initTheme();
syncWindowTheme(getThemePreference());
document.documentElement.lang = lang;
document.title = t("appName");

const root = document.getElementById("root");
if (!root) throw new Error("missing #root element");

createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
