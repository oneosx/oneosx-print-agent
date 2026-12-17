import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { getAdminSession, getSettings, onSignedOut, serverMode, toIpcError, type AdminSession, type IpcError } from "./api";
import { getStoredLanguage, initI18n } from "./i18n";
import { t } from "./i18n/desktop";
import { getThemePreference, initTheme } from "./theme";
import "./index.css";

initTheme();

// Server mode: the admin API answers only with a session; without one the
// page shows the login (or first-run setup) screen instead of the app.
let session: AdminSession | null = null;
let sessionError: IpcError | null = null;
if (serverMode) {
  try {
    session = await getAdminSession();
  } catch (reason) {
    sessionError = toIpcError(reason);
  }
}
const signedIn = !serverMode || session?.authenticated === true;

// The language must be known before any module that calls `t()` at load
// time is evaluated, so the app is imported only afterwards. The admin page
// keeps it per browser (like the phone page), so the login screen and the
// app agree and each admin picks their own.
const language = serverMode
  ? getStoredLanguage()
  : await getSettings().then(
      (settings) => settings.language,
      (reason: unknown) => {
        console.warn("cannot read the language setting", reason);
        return null;
      },
    );
await initI18n(language, ["desktop", "errors"]);

const [app, { syncWindowTheme }] = await Promise.all([
  signedIn ? import("./desktop/App") : null,
  import("./desktop/theme"),
]);

syncWindowTheme(getThemePreference());
document.title = t("appName");

const element = document.getElementById("root");
if (!element) throw new Error("missing #root element");
const root = createRoot(element);

async function showAuth(current: AdminSession | null, error: IpcError | null): Promise<void> {
  // Lazy like the app: it calls `t()` at load time, and the desktop window never needs it.
  const { AuthScreen } = await import("./desktop/AuthScreen");
  root.render(
    <StrictMode>
      <AuthScreen setupRequired={current?.setupRequired === true} error={error} />
    </StrictMode>,
  );
}

if (app) {
  // An expired or revoked session (any 401 `unauthorized`) or a logout
  // replaces the app with the login screen; signing in again reloads.
  let shown = false;
  onSignedOut(() => {
    if (shown) return;
    shown = true;
    void getAdminSession().then(
      (current) => showAuth(current, null),
      (reason: unknown) => showAuth(null, toIpcError(reason)),
    );
  });
  root.render(
    <StrictMode>
      <app.App />
    </StrictMode>,
  );
} else {
  await showAuth(session, sessionError);
}
