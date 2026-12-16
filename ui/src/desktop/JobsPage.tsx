import { Inbox } from "lucide-react";

import type { JobRecord } from "../api";
import { t, type DesktopMessageKey } from "../i18n/desktop";
import { errorText } from "../i18n/errors";
import { formatDateTime, formatTimestamp } from "./format";
import { useAction, useNow } from "./hooks";
import { JobStateBadge, sourceLabel, spoolerStatusLabel } from "./status";
import { useStore } from "./store";
import { Button, EmptyState, ErrorMessage, LoadError, LoadingRegion, PageHeader, Skeleton } from "./ui";

const HEAD_CLASS =
  "sticky top-0 z-10 border-b border-line bg-surface-2 px-3 py-2.5 text-left text-xs font-medium whitespace-nowrap text-fg-muted first:pl-4 last:pr-4";
const CELL_CLASS = "px-3 py-2.5 align-top first:pl-4 last:pr-4";
const COLUMNS: readonly DesktopMessageKey[] = ["colTime", "colDocument", "colSourcePrinter", "colState"];

export function JobsPage() {
  const { state } = useStore();
  const now = useNow(60_000);

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <PageHeader title={t("pageJobs")} description={t("jobsDescription")} />

      {state.jobsLoad.status === "loading" && (
        <LoadingRegion>
          <div className="overflow-hidden rounded-xl border border-line bg-surface elevation-card">
            <div className="h-9.5 border-b border-line bg-surface-2" />
            {[0, 1, 2, 3].map((i) => (
              <div key={i} className="flex items-center gap-6 border-b border-line px-4 py-4 last:border-0">
                <Skeleton className="h-4 w-16" />
                <Skeleton className="h-4 flex-1" />
                <Skeleton className="h-4 w-32" />
                <Skeleton className="h-4 w-28" />
                <Skeleton className="h-5.5 w-16 rounded-full" />
              </div>
            ))}
          </div>
        </LoadingRegion>
      )}
      {state.jobsLoad.status === "error" && <LoadError error={state.jobsLoad.error} />}
      {state.jobsLoad.status === "ready" && state.jobs.length === 0 && (
        <EmptyState icon={Inbox} title={t("jobsEmpty")} text={t("jobsEmptyText")} />
      )}
      {state.jobsLoad.status === "ready" && state.jobs.length > 0 && (
        <div className="min-h-64 flex-1 overflow-auto rounded-xl border border-line bg-surface elevation-card">
          <table className="w-full min-w-[34rem] table-fixed border-separate border-spacing-0 text-sm">
            <colgroup>
              <col className="w-[6rem]" />
              <col />
              <col className="w-[27%]" />
              <col className="w-[8rem]" />
              <col className="w-[6.5rem]" />
            </colgroup>
            <thead>
              <tr>
                {COLUMNS.map((column) => (
                  <th key={column} scope="col" className={HEAD_CLASS}>
                    {t(column)}
                  </th>
                ))}
                <th scope="col" className={HEAD_CLASS}>
                  <span className="sr-only">{t("colActions")}</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {state.jobs.map((job) => (
                <JobRow key={job.id} job={job} now={now} />
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}

function JobRow({ job, now }: { job: JobRecord; now: Date }) {
  const { actions } = useStore();
  const cancel = useAction(actions.cancelJob);
  const source = sourceLabel(job.source);
  const reason = job.error ? errorText(job.error.code, job.error.message) : "";
  const kind = t(`contentType.${job.contentType}`);
  const pages = job.pages === undefined ? null : t("pagesValue", { pages: job.pages });
  const count = job.copies > 1 ? `×${String(job.copies)}` : null;
  const usage = pages && count ? `${pages} ${count}` : (pages ?? count);
  const meta = usage ? `${kind} · ${usage}` : kind;
  const tracking = job.tracking
    ? job.spooler
      ? spoolerStatusLabel(job.spooler)
      : t("jobTracking")
    : "";

  return (
    <tr className="transition-colors duration-150 hover:bg-surface-2/60 [&:last-child>td]:border-0 [&>td]:border-b [&>td]:border-line">
      <td
        className={`${CELL_CLASS} text-[13px] whitespace-nowrap text-fg-muted tabular-nums`}
        title={formatDateTime(job.createdAt)}
      >
        <span className="block leading-5">{formatTimestamp(job.createdAt, now)}</span>
      </td>
      <td className={CELL_CLASS}>
        <span className="block truncate leading-5 text-fg" title={job.documentName}>
          {job.documentName}
        </span>
        <span className="block truncate text-xs leading-5 text-fg-subtle tabular-nums">{meta}</span>
      </td>
      <td className={CELL_CLASS}>
        <span
          className={`block truncate leading-5 text-fg ${job.source.kind === "origin" ? "font-mono text-xs" : ""}`}
          title={source}
        >
          {source}
        </span>
        <span className="block truncate text-xs leading-5 text-fg-subtle" title={job.printerName}>
          {job.printerName}
        </span>
      </td>
      <td className={CELL_CLASS}>
        <JobStateBadge state={job.state} />
        {tracking && (
          <span className="mt-1 block truncate text-xs leading-4 text-fg-muted" title={tracking}>
            {tracking}
          </span>
        )}
        {reason && (
          <span className="mt-1 block truncate text-xs leading-4 text-danger" title={reason}>
            {reason}
          </span>
        )}
        <ErrorMessage error={cancel.error} className="mt-1 text-xs" />
      </td>
      <td className={`${CELL_CLASS} py-1.5 text-right`}>
        {job.state === "queued" && (
          <Button
            size="sm"
            variant="ghost"
            busy={cancel.busy}
            onClick={() => {
              void cancel.run(job.id);
            }}
          >
            {t("cancelJob")}
          </Button>
        )}
      </td>
    </tr>
  );
}
