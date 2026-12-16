import { useEffect, useState } from "react";

import { getServiceStatus, getVersion, type ServiceStatus } from "./api";
import { t } from "./i18n";

type Loaded<T> = { kind: "loading" } | { kind: "ok"; value: T } | { kind: "error"; message: string };

export function App() {
  const [status, setStatus] = useState<Loaded<ServiceStatus>>({ kind: "loading" });
  const [version, setVersion] = useState<string | null>(null);

  // The status is fixed once the window opens: the service binds before the
  // window is created and never rebinds.
  useEffect(() => {
    getServiceStatus().then(
      (value) => { setStatus({ kind: "ok", value }); },
      (err: unknown) => {
        // Tauri rejects IPC calls with the serialized error, usually a string.
        setStatus({ kind: "error", message: err instanceof Error ? err.message : String(err) });
      },
    );
    getVersion().then(setVersion, () => { setVersion(null); });
  }, []);

  return (
    <div className="mx-auto flex min-h-screen max-w-3xl flex-col gap-6 px-8 py-10">
      <header className="flex items-baseline justify-between">
        <h1 className="text-2xl font-semibold tracking-tight">{t("appName")}</h1>
        {version && (
          <span className="text-sm text-slate-500 dark:text-slate-400">{t("version", { version })}</span>
        )}
      </header>
      <ServiceCard status={status} />
    </div>
  );
}

function ServiceCard({ status }: { status: Loaded<ServiceStatus> }) {
  const badge =
    status.kind === "loading"
      ? { text: t("serviceStarting"), tone: "bg-slate-400" }
      : status.kind === "ok" && status.value.state === "running"
        ? { text: t("serviceRunning"), tone: "bg-emerald-500" }
        : { text: t("serviceFailed"), tone: "bg-rose-500" };

  return (
    <section className="rounded-2xl border border-slate-200 bg-white p-6 shadow-sm dark:border-slate-800 dark:bg-slate-900">
      <div className="flex items-center justify-between">
        <h2 className="text-lg font-medium">{t("serviceTitle")}</h2>
        <span className="flex items-center gap-2 text-sm">
          <span className={`size-2.5 rounded-full ${badge.tone}`} aria-hidden />
          {badge.text}
        </span>
      </div>
      <div className="mt-4 text-sm">
        <ServiceDetail status={status} />
      </div>
    </section>
  );
}

function ServiceDetail({ status }: { status: Loaded<ServiceStatus> }) {
  switch (status.kind) {
    case "loading":
      return null;
    case "error":
      return <p className="text-rose-600 dark:text-rose-400">{t("ipcFailed", { message: status.message })}</p>;
    case "ok":
      break;
  }
  const value = status.value;
  if (value.state === "failed") {
    return (
      <div className="space-y-1">
        <p className="text-rose-600 dark:text-rose-400">{t(`error.${value.code}`)}</p>
        <p className="text-slate-500 dark:text-slate-400">{t("errorDetail", { message: value.message })}</p>
      </div>
    );
  }
  return (
    <div className="space-y-3">
      <dl className="flex gap-3">
        <dt className="text-slate-500 dark:text-slate-400">{t("serviceAddress")}</dt>
        <dd className="font-mono select-all">http://127.0.0.1:{value.port}</dd>
      </dl>
      <p className="text-slate-500 dark:text-slate-400">{t("serviceHint")}</p>
    </div>
  );
}
