import { TriangleAlert } from "lucide-react";
import { useState } from "react";

import { t } from "../i18n/desktop";
import { AboutPage } from "./AboutPage";
import { AccessPage } from "./AccessPage";
import { HelpPage } from "./HelpPage";
import { JobsPage } from "./JobsPage";
import { LogsPage } from "./LogsPage";
import { OriginRequests } from "./OriginRequests";
import { OverviewPage } from "./OverviewPage";
import { PrintersPage } from "./PrintersPage";
import { SettingsPage } from "./SettingsPage";
import { Sidebar } from "./Sidebar";
import { StoreProvider, useStore } from "./store";
import { ToastProvider } from "./toast";
import { ErrorMessage } from "./ui";

const PAGES = ["overview", "printers", "jobs", "access", "logs", "help", "settings", "about"] as const;
export type Page = (typeof PAGES)[number];

// Kept for the window's lifetime so a reload (e.g. after changing the
// language) stays on the same page.
const PAGE_KEY = "oneosx.page";

function storedPage(): Page {
  let stored: string | null = null;
  try {
    stored = sessionStorage.getItem(PAGE_KEY);
  } catch {
    // Storage unavailable: start on the overview.
  }
  return PAGES.find((page) => page === stored) ?? "overview";
}

function storePage(page: Page): void {
  try {
    sessionStorage.setItem(PAGE_KEY, page);
  } catch {
    // Not persisted; a reload starts on the overview.
  }
}

export function App() {
  return (
    <StoreProvider>
      <ToastProvider>
        <Shell />
      </ToastProvider>
    </StoreProvider>
  );
}

function Shell() {
  const [page, setPageState] = useState(storedPage);
  const setPage = (next: Page) => {
    setPageState(next);
    storePage(next);
  };

  return (
    <div className="relative flex h-full min-h-0 overflow-hidden">
      <Sidebar page={page} onNavigate={setPage} />
      <main className="flex min-w-0 flex-1 flex-col overflow-x-hidden overflow-y-auto overscroll-contain [scrollbar-gutter:stable]">
        <LiveErrorBanner />
        <OriginRequests />
        {/* Jobs and Logs fill the window and scroll inside; other pages grow
            with their content so the main area scrolls. */}
        <div
          className={`mx-auto flex w-full max-w-5xl flex-col px-6 pt-7 pb-8 md:px-10 md:pt-8 ${
            page === "jobs" || page === "logs" ? "min-h-0 flex-1" : "shrink-0 grow"
          }`}
        >
          {page === "overview" && <OverviewPage onNavigate={setPage} />}
          {page === "printers" && <PrintersPage />}
          {page === "jobs" && <JobsPage />}
          {page === "access" && <AccessPage />}
          {page === "logs" && <LogsPage />}
          {page === "help" && <HelpPage onNavigate={setPage} />}
          {page === "settings" && <SettingsPage />}
          {page === "about" && <AboutPage />}
        </div>
      </main>
    </div>
  );
}

function LiveErrorBanner() {
  const { state } = useStore();
  if (!state.liveError) return null;
  return (
    <div className="flex items-start gap-2.5 border-b border-warning-line bg-warning-soft px-6 py-2.5 text-sm text-fg md:px-10">
      <TriangleAlert className="mt-0.5 size-4 shrink-0 text-warning" aria-hidden />
      <div className="min-w-0">
        <p>{t("liveFailed")}</p>
        <ErrorMessage error={state.liveError} className="mt-1" />
      </div>
    </div>
  );
}
