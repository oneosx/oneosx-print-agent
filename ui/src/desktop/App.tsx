import { TriangleAlert } from "lucide-react";
import { useState } from "react";

import { t } from "../i18n/desktop";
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

export type Page = "overview" | "printers" | "jobs" | "access" | "logs" | "help" | "settings";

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
  const [page, setPage] = useState<Page>("overview");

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
