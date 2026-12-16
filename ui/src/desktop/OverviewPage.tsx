import { ArrowUpRight, Code, Server } from "lucide-react";
import type { ReactNode } from "react";

import type { ServiceStatus } from "../api";
import { t } from "../i18n/desktop";
import { errorText } from "../i18n/errors";
import type { Page } from "./App";
import { CopyButton } from "./CopyButton";
import { isToday } from "./format";
import { useNow } from "./hooks";
import { serviceLabel, serviceTone } from "./status";
import { useStore, type Load } from "./store";
import { Badge, Card, LoadError, LoadingRegion, PageHeader, Skeleton } from "./ui";

export function OverviewPage({ onNavigate }: { onNavigate: (page: Page) => void }) {
  const { state } = useStore();
  const now = useNow(60_000);

  const readyPrinters = state.printers.filter((p) => p.status.state === "ready").length;
  const jobsToday = state.jobs.filter((job) => isToday(job.createdAt, now));
  const failedToday = jobsToday.filter((job) => job.state === "failed").length;
  const defaultPrinter = state.printers.find((p) => p.isDefault);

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
          <ServiceDetail service={state.service} load={state.overviewLoad} />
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

      <SdkSnippet printerId={defaultPrinter?.id ?? null} />
    </>
  );
}

function ServiceDetail({ service, load }: { service: ServiceStatus | null; load: Load }) {
  if (!service) {
    if (load.status === "error") return <LoadError error={load.error} />;
    return (
      <LoadingRegion>
        <div className="grid grid-cols-[7rem_1fr] gap-x-6 gap-y-3">
          <Skeleton className="h-5 w-20" />
          <Skeleton className="h-5 w-44" />
          <Skeleton className="h-5 w-24" />
          <Skeleton className="h-5 w-56" />
        </div>
      </LoadingRegion>
    );
  }

  if (service.state === "failed") {
    return (
      <div className="flex flex-col gap-1 text-sm">
        <p className="font-medium text-danger">{errorText(service.error.code, service.error.message)}</p>
        <p className="text-fg-muted">{t("serviceFailedHint")}</p>
        <p className="text-xs text-fg-subtle">{t("errorDetail", { message: service.error.message })}</p>
      </div>
    );
  }

  const port = String(service.port);
  const addresses = service.addresses ?? [];
  return (
    <dl className="grid grid-cols-[7rem_1fr] items-baseline gap-x-6 gap-y-3 text-sm">
      <dt className="text-fg-muted">{t("serviceLocalAddress")}</dt>
      <dd className="font-mono text-[13px] text-fg select-all">{`http://127.0.0.1:${port}`}</dd>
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

function SdkSnippet({ printerId }: { printerId: string | null }) {
  const lines = [
    `import { connect } from "@oneosx/print-agent";`,
    ``,
    `const agent = await connect(); // ${t("sdkCommentConnect")}`,
    `const job = await agent.print({`,
    `  printer: ${JSON.stringify(printerId ?? "printer-id")}, // ${t("sdkCommentPrinter")}`,
    `  content: {`,
    `    type: "label",`,
    `    label: {`,
    `      widthMm: 100,`,
    `      heightMm: 150,`,
    `      title: order.carrier,`,
    `      barcode: { value: order.waybillNo },`,
    `      lines: [order.receiver, order.address],`,
    `    },`,
    `  },`,
    `  idempotencyKey: order.id, // ${t("sdkCommentIdempotency")}`,
    `});`,
    `await job.done(); // ${t("sdkCommentDone")}`,
  ];

  return (
    <Card className="overflow-hidden">
      <div className="flex items-start justify-between gap-4 p-5 pb-4">
        <div className="min-w-0">
          <h2 className="flex items-center gap-2 text-[15px] font-semibold text-fg">
            <Code className="size-4 text-fg-subtle" strokeWidth={1.9} aria-hidden />
            {t("sdkTitle")}
          </h2>
          <p className="mt-1 text-sm text-fg-muted">{t("sdkDescription")}</p>
        </div>
        <CopyButton text={lines.join("\n")} />
      </div>
      <pre className="overflow-x-auto border-t border-line bg-well px-5 py-4 font-mono text-[12.5px] leading-[1.7] text-fg">
        <code>
          {lines.map((line, index) => {
            const comment = line.indexOf(" // ");
            return (
              <span key={index} className="block">
                {comment < 0 ? (
                  line || " "
                ) : (
                  <>
                    {line.slice(0, comment)}
                    <span className="text-fg-subtle">{line.slice(comment)}</span>
                  </>
                )}
              </span>
            );
          })}
        </code>
      </pre>
    </Card>
  );
}
