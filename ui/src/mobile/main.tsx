import { StrictMode, Suspense } from "react";
import { createRoot } from "react-dom/client";

import { getStoredLanguage, initI18n } from "../i18n";
import { t } from "../i18n/mobile";
import { initTheme, onThemeChange, type Theme } from "../theme";
import "./mobile.css";

// Browser chrome (status bar, address bar) matches the page canvas.
const CANVAS: Record<Theme, string> = { light: "#f4f5f7", dark: "#09090b" };
const themeColor = document.querySelector<HTMLMetaElement>('meta[name="theme-color"]');
onThemeChange((theme) => {
  themeColor?.setAttribute("content", CANVAS[theme]);
});
initTheme();

// The language must be known before any module that calls `t()` at load
// time is evaluated, so the app is imported only afterwards.
await initI18n(getStoredLanguage(), ["mobile", "errors"]);
document.title = t("appName");

const [{ App, Loading }, { startSession, takePairCode }] = await Promise.all([import("./App"), import("./session")]);

// Started once outside React: the pairing code is single use, so it must not
// be redeemed again by a re-render or StrictMode's double effects.
const pairCode = takePairCode();
const session = startSession(pairCode);

// A QR code opened in an already-open tab only changes the hash; start over
// so the new code is redeemed.
window.addEventListener("hashchange", () => {
  if (new URLSearchParams(location.hash.slice(1)).has("pair")) location.reload();
});

const root = document.getElementById("root");
if (!root) throw new Error("missing #root element");

createRoot(root).render(
  <StrictMode>
    <Suspense fallback={<Loading pairing={pairCode !== null} />}>
      <App initial={session} />
    </Suspense>
  </StrictMode>,
);
