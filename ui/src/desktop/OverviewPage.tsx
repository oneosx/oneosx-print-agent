import { ArrowRight, ArrowUpRight, Server } from "lucide-react";
import type { ReactNode } from "react";

import { serverMode, type BluetoothStatus, type ServiceStatus } from "../api";
import { t } from "../i18n/desktop";
import { errorText } from "../i18n/errors";
import type { Page } from "./App";
import { isToday } from "./format";
import { useNow } from "./hooks";
import { bluetoothText, serviceLabel, serviceTone } from "./status";
import { useStore, type Load } from "./store";
import { Badge, Card, LoadError, LoadingRegion, PageHeader, Skeleton } from "./ui";

export function OverviewPage({ onNavigate }: { onNavigate: (page: Page) => void }) {
  const { state } = useStore();
  const now = useNow(60_000);

  const readyPrinters = state.printers.filter((p) => p.status.state === "ready").length;
  const jobsToday = state.jobs.filter((job) => isToday(job.createdAt, now));
  const failedToday = jobsToday.filter((job) => job.state === "failed").length;

  return (
    <>
      <PageHeader title={t("pageOverview")} />

      <Card className="mb-4 p-5">
        <div className="flex items-center justify-between gap-4">
          <h2 className="flex items-center gap-2 text-[15px] font-semibold text-fg">
            <Server className="size-4 text-fg-subtle" strokeWidth={1.9} aria-hidden />
            {t("serviceTitle")}
          </h2>
          <Badge tone={serviceTone(state.service)} dot>
            {serviceLabel(state.service)}
          </Badge>
        </div>
        <div className="mt-4">
          <ServiceDetail service={state.service} bluetooth={state.bluetooth} load={state.overviewLoad} />
        </div>
      </Card>

      <div className="mb-4 grid grid-cols-3 gap-4">
        <Stat
          label={t("statPrintersReady")}
          load={state.printersLoad}
          onClick={() => {
            onNavigate("printers");
          }}
        >
          {readyPrinters}
          <span className="ml-1.5 text-xl text-fg-subtle">/ {state.printers.length}</span>
        </Stat>
        <Stat
          label={t("statJobsToday")}
          load={state.jobsLoad}
          onClick={() => {
            onNavigate("jobs");
          }}
        >
          {jobsToday.length}
        </Stat>
        <Stat
          label={t("statFailedToday")}
          load={state.jobsLoad}
          alert={failedToday > 0}
          onClick={() => {
            onNavigate("jobs");
          }}
        >
          {failedToday}
        </Stat>
      </div>

      <p className="text-sm text-fg-muted">
        <button
          type="button"
          onClick={() => {
            onNavigate("help");
          }}
          className="focus-ring inline-flex cursor-default items-center gap-1 rounded-md font-medium text-accent-text transition-colors duration-150 hover:text-fg"
        >
          {t("overviewHelpLink")}
          <ArrowRight className="size-3.5" strokeWidth={2} aria-hidden />
        </button>
      </p>
    </>
  );
}

function ServiceDetail({
  service,
  bluetooth,
  load,
}: {
  service: ServiceStatus | null;
  bluetooth: BluetoothStatus | null;
  load: Load;
}) {
  if (!service) {
    if (load.status === "error") return <LoadError error={load.error} />;
    return (
      <LoadingRegion>
        <div className="grid grid-cols-[7rem_1fr] gap-x-6 gap-y-3">
          <Skeleton className="h-5 w-20" />
          <Skeleton className="h-5 w-44" />
          <Skeleton className="h-5 w-24" />
          <Skeleton className="h-5 w-56" />
          <Skeleton className="h-5 w-16" />
          <Skeleton className="h-5 w-40" />
        </div>
      </LoadingRegion>
    );
  }

  // Bluetooth runs independently of the HTTP service.
  const bluetoothRow = bluetooth && (
    <>
      <dt className="text-fg-muted">{t("serviceBluetooth")}</dt>
      <dd
        className={
          bluetooth.state === "unavailable"
            ? "text-warning"
            : bluetooth.state === "advertising"
              ? "text-fg"
              : "text-fg-subtle"
        }
      >
        {bluetoothText(bluetooth)}
      </dd>
    </>
  );

  if (service.state === "failed") {
    return (
      <div className="flex flex-col gap-4">
        <div className="flex flex-col gap-1 text-sm">
          <p className="font-medium text-danger">{errorText(service.error.code, service.error.message)}</p>
          <p className="text-fg-muted">{t("serviceFailedHint")}</p>
          <p className="text-xs text-fg-subtle">{t("errorDetail", { message: service.error.message })}</p>
        </div>
        {bluetoothRow && (
          <dl className="grid grid-cols-[7rem_1fr] items-baseline gap-x-6 gap-y-3 text-sm">{bluetoothRow}</dl>
        )}
      </div>
    );
  }

  const port = String(service.port);
  const addresses = service.addresses ?? [];
  return (
    <dl className="grid grid-cols-[7rem_1fr] items-baseline gap-x-6 gap-y-3 text-sm">
      {/* The server's loopback address is useless to a browser on another machine. */}
      {!serverMode && (
        <>
          <dt className="text-fg-muted">{t("serviceLocalAddress")}</dt>
          <dd className="font-mono text-[13px] text-fg select-all">{`http://127.0.0.1:${port}`}</dd>
        </>
      )}
      <dt className="text-fg-muted">{t("serviceLanAddresses")}</dt>
      <dd>
        {!service.lan && <span className="text-fg-subtle">{t("serviceLanOff")}</span>}
        {service.lan && addresses.length === 0 && <span className="text-warning">{t("serviceLanNoAddress")}</span>}
        {service.lan && addresses.length > 0 && (
          <ul className="flex flex-col gap-1 font-mono text-[13px] text-fg">
            {addresses.map((address) => (
              <li key={address} className="select-all">{`http://${address}:${port}`}</li>
            ))}
          </ul>
        )}
      </dd>
      {bluetoothRow}
    </dl>
  );
}

function Stat({
  label,
  load,
  alert = false,
  onClick,
  children,
}: {
  label: string;
  load: Load;
  alert?: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="focus-ring group cursor-default rounded-xl border border-line bg-surface p-4 text-left elevation-card transition-[border-color,background-color] duration-150 hover:border-line-strong hover:bg-surface-2/50"
    >
      <span className="flex items-center justify-between text-[13px] text-fg-muted">
        {label}
        <ArrowUpRight
          className="size-3.5 text-fg-subtle opacity-0 transition-opacity duration-150 group-hover:opacity-100 group-focus-visible:opacity-100"
          aria-hidden
        />
      </span>
      <span
        className={`mt-1.5 flex h-8 items-center text-[26px] leading-none font-semibold tracking-tight tabular-nums ${alert ? "text-danger" : "text-fg"}`}
      >
        {load.status === "ready" ? children : load.status === "loading" ? <Skeleton className="h-6 w-12" /> : "–"}
      </span>
    </button>
  );
}
