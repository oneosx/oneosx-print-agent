import { TriangleAlert } from "lucide-react";
import { lazy, Suspense, useEffect, useState } from "react";

import { getDesignRequest, onAgentEvent, serverMode } from "../api";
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
import { ErrorMessage, Spinner } from "./ui";

// The designer is large and loads its own catalog; fetch it on first visit.
const DesignerPage = lazy(() => import("../designer/DesignerPage"));

const PAGES = ["overview", "printers", "jobs", "templates", "access", "logs", "help", "settings", "about"] as const;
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

  useDesignRequests(setPageState);
  const designer = page === "templates";

  return (
    <div className="relative flex h-full min-h-0 overflow-hidden">
      <Sidebar page={page} onNavigate={setPage} />
      <main
        className={`flex min-w-0 flex-1 flex-col ${
          designer
            ? "overflow-hidden"
            : "overflow-x-hidden overflow-y-auto overscroll-contain [scrollbar-gutter:stable]"
        }`}
      >
        <LiveErrorBanner />
        <OriginRequests />
        {designer ? (
          // The designer fills the whole area beside the sidebar and scrolls its own panes.
          <div className="flex min-h-0 min-w-0 flex-1 flex-col">
            <Suspense
              fallback={
                <div className="flex flex-1 items-center justify-center">
                  <Spinner label={t("loading")} />
                </div>
              }
            >
              <DesignerPage />
            </Suspense>
          </div>
        ) : (
          <PageContent page={page} onNavigate={setPage} />
        )}
      </main>
    </div>
  );
}

function PageContent({ page, onNavigate }: { page: Page; onNavigate: (page: Page) => void }) {
  return (
    // Jobs and Logs fill the window and scroll inside; other pages grow
    // with their content so the main area scrolls.
    <div
      className={`mx-auto flex w-full max-w-5xl flex-col px-6 pt-7 pb-8 md:px-10 md:pt-8 ${
        page === "jobs" || page === "logs" ? "min-h-0 flex-1" : "shrink-0 grow"
      }`}
    >
      {page === "overview" && <OverviewPage onNavigate={onNavigate} />}
      {page === "printers" && <PrintersPage />}
      {page === "jobs" && <JobsPage />}
      {page === "access" && <AccessPage onNavigate={onNavigate} />}
      {page === "logs" && <LogsPage />}
      {page === "help" && <HelpPage onNavigate={onNavigate} />}
      {page === "settings" && <SettingsPage />}
      {page === "about" && <AboutPage />}
    </div>
  );
}

/**
 * Opens the designer when a web page asks for a design session: on the
 * `designRequested` event, and at startup for a session opened before the
 * window loaded. The server never hosts design sessions.
 */
function useDesignRequests(setPage: (page: Page) => void): void {
  useEffect(() => {
    if (serverMode) return;
    let disposed = false;
    let unlisten: (() => void) | null = null;
    const open = () => {
      setPage("templates");
      storePage("templates");
    };
    onAgentEvent((event) => {
      if (event.type === "designRequested") open();
    }).then(
      (fn) => {
        if (disposed) fn();
        else unlisten = fn;
      },
      () => {
        // The store reports a failed event subscription.
      },
    );
    getDesignRequest().then(
      (request) => {
        if (request && !disposed) open();
      },
      () => {
        // The designer asks again when it opens and shows any error.
      },
    );
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [setPage]);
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
