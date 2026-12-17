import {
  Code,
  Download,
  FileText,
  Globe,
  Image as ImageIcon,
  Inbox,
  LayoutTemplate,
  Tag,
  Type,
  type LucideIcon,
} from "lucide-react";
import { useEffect, useId, useRef, useState, type ReactNode } from "react";

import {
  jobOutput,
  saveJobOutput,
  serverMode,
  toIpcError,
  type ContentType,
  type IpcError,
  type JobOutput,
  type JobRecord,
} from "../api";
import { t, type DesktopMessageKey } from "../i18n/desktop";
import { errorText } from "../i18n/errors";
import { CopyButton } from "./CopyButton";
import { formatBytes, formatDateTime, formatTimestamp } from "./format";
import { useAction, useNow } from "./hooks";
import { JobStateBadge, sourceLabel, spoolerStatusLabel } from "./status";
import { useStore } from "./store";
import { useJobThumbnail } from "./thumbnails";
import { useToast } from "./toast";
import { Button, Dialog, EmptyState, ErrorMessage, LoadError, LoadingRegion, PageHeader, Skeleton } from "./ui";

const HEAD_CLASS =
  "sticky top-0 z-10 border-b border-line bg-surface-2 px-3 py-2.5 text-left text-xs font-medium whitespace-nowrap text-fg-muted first:pl-4 last:pr-4";
const CELL_CLASS = "px-3 py-2.5 align-top first:pl-4 last:pr-4";
const COLUMNS: readonly DesktopMessageKey[] = ["colTime", "colDocument", "colSourcePrinter", "colState"];

const CONTENT_ICONS: Record<ContentType, LucideIcon> = {
  raw: Code,
  text: Type,
  label: Tag,
  pdf: FileText,
  image: ImageIcon,
  html: Globe,
  template: LayoutTemplate,
};

export function JobsPage() {
  const { state } = useStore();
  const now = useNow(60_000);
  const [selected, setSelected] = useState<string | null>(null);
  // The live record: details follow the job's events while open.
  const detail = selected === null ? null : (state.jobs.find((job) => job.id === selected) ?? null);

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
                <Skeleton className="size-9 rounded-md" />
                <Skeleton className="h-4 flex-1" />
                <Skeleton className="h-4 w-32" />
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
                <JobRow
                  key={job.id}
                  job={job}
                  now={now}
                  onOpen={() => {
                    setSelected(job.id);
                  }}
                />
              ))}
            </tbody>
          </table>
        </div>
      )}

      <JobDetailDialog
        job={detail}
        onClose={() => {
          setSelected(null);
        }}
      />
    </div>
  );
}

function jobMeta(job: JobRecord): string {
  const kind = t(`contentType.${job.contentType}`);
  const pages = job.pages === undefined ? null : t("pagesValue", { pages: job.pages });
  const count = job.copies > 1 ? `×${String(job.copies)}` : null;
  const usage = pages && count ? `${pages} ${count}` : (pages ?? count);
  return usage ? `${kind} · ${usage}` : kind;
}

function jobTracking(job: JobRecord): string {
  if (!job.tracking) return "";
  return job.spooler ? spoolerStatusLabel(job.spooler) : t("jobTracking");
}

function JobRow({ job, now, onOpen }: { job: JobRecord; now: Date; onOpen: () => void }) {
  const { actions } = useStore();
  const cancel = useAction(actions.cancelJob);
  const source = sourceLabel(job.source);
  const reason = job.error ? errorText(job.error.code, job.error.message) : "";
  const tracking = jobTracking(job);

  return (
    // The document button is the keyboard target; the whole row opens the details for the pointer.
    <tr
      onClick={onOpen}
      className="transition-colors duration-150 hover:bg-surface-2/60 [&:last-child>td]:border-0 [&>td]:border-b [&>td]:border-line"
    >
      <td
        className={`${CELL_CLASS} text-[13px] whitespace-nowrap text-fg-muted tabular-nums`}
        title={formatDateTime(job.createdAt)}
      >
        <span className="block leading-5">{formatTimestamp(job.createdAt, now)}</span>
      </td>
      <td className={CELL_CLASS}>
        <div className="flex min-w-0 items-start gap-3">
          <JobThumbnail job={job} />
          <div className="min-w-0 flex-1">
            <button
              type="button"
              onClick={(event) => {
                event.stopPropagation();
                onOpen();
              }}
              aria-haspopup="dialog"
              title={job.documentName}
              className="focus-ring -mx-1 block max-w-[calc(100%+0.5rem)] cursor-default truncate rounded px-1 text-left leading-5 text-fg"
            >
              {job.documentName}
            </button>
            <span className="block truncate text-xs leading-5 text-fg-subtle tabular-nums">{jobMeta(job)}</span>
          </div>
        </div>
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
            onClick={(event) => {
              event.stopPropagation();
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

/** Page 1 on white paper when the agent kept it, else the content type's icon. */
function JobThumbnail({ job }: { job: JobRecord }) {
  const ref = useRef<HTMLSpanElement>(null);
  const thumbnail = useJobThumbnail(job.id, job.thumbnail === true, ref);
  const Icon = CONTENT_ICONS[job.contentType];

  return (
    <span
      ref={ref}
      aria-hidden
      className="flex size-10 shrink-0 items-center justify-center overflow-hidden rounded-md border border-line bg-surface-2 text-fg-subtle"
    >
      {thumbnail.status === "ready" ? (
        <img src={thumbnail.url} alt="" draggable={false} className="size-full bg-white object-contain" />
      ) : job.thumbnail && thumbnail.status === "loading" ? (
        <Skeleton className="size-full rounded-none" />
      ) : (
        <Icon className="size-4" strokeWidth={1.8} />
      )}
    </span>
  );
}

function JobDetailDialog({ job, onClose }: { job: JobRecord | null; onClose: () => void }) {
  return (
    <Dialog open={job !== null} onClose={onClose} size="lg" title={job?.documentName ?? t("jobDetails")}>
      {job && <JobDetail job={job} />}
    </Dialog>
  );
}

function JobDetail({ job }: { job: JobRecord }) {
  const thumbnail = useJobThumbnail(job.id, job.thumbnail === true);
  const tracking = jobTracking(job);
  const fields: [DesktopMessageKey, ReactNode][] = [
    [
      "jobFieldState",
      <span key="state" className="flex flex-wrap items-center gap-2">
        <JobStateBadge state={job.state} />
        {tracking && <span className="text-xs text-fg-muted">{tracking}</span>}
      </span>,
    ],
    ["jobFieldContent", jobMeta(job)],
    ["jobFieldPrinter", job.printerName],
    [
      "jobFieldSource",
      <span key="source" className={job.source.kind === "origin" ? "font-mono text-[13px]" : ""}>
        {sourceLabel(job.source)}
      </span>,
    ],
    ["jobFieldCopies", String(job.copies)],
    ["jobFieldCreated", formatDateTime(job.createdAt)],
    ["jobFieldUpdated", formatDateTime(job.updatedAt)],
    [
      "jobFieldId",
      <span key="id" className="font-mono text-[13px] select-all">
        {job.id}
      </span>,
    ],
  ];
  if (job.systemJobId !== undefined) {
    fields.push(["jobFieldSystemJob", <span className="tabular-nums">{job.systemJobId}</span>]);
  }

  return (
    <div className="flex flex-col gap-5">
      <div className={`grid gap-5 ${job.thumbnail ? "sm:grid-cols-[11rem_minmax(0,1fr)]" : ""}`}>
        {job.thumbnail && (
          <div className="flex h-56 items-center justify-center self-start overflow-hidden rounded-lg border border-line bg-well p-3">
            {thumbnail.status === "ready" && (
              <img
                src={thumbnail.url}
                alt={t("jobThumbnailAlt")}
                draggable={false}
                className="max-h-full max-w-full bg-white object-contain shadow-[0_1px_3px_rgb(0_0_0/0.15)]"
              />
            )}
            {thumbnail.status === "loading" && <Skeleton className="h-full w-3/4" />}
            {thumbnail.status === "error" && (
              <ImageIcon className="size-6 text-fg-subtle" strokeWidth={1.6} aria-label={t("jobThumbnailAlt")} />
            )}
          </div>
        )}
        <dl className="grid grid-cols-[max-content_minmax(0,1fr)] content-start gap-x-5 gap-y-2.5 text-sm">
          {fields.map(([label, value]) => (
            <div key={label} className="contents">
              <dt className="leading-6 text-fg-muted">{t(label)}</dt>
              <dd className="min-w-0 leading-6 break-words text-fg">{value}</dd>
            </div>
          ))}
        </dl>
      </div>

      {job.error && (
        <div className="rounded-lg border border-danger-line bg-danger-soft px-4 py-3">
          <p className="text-[13px] font-medium text-fg">{t("jobFailReason")}</p>
          <ErrorMessage error={toIpcError(job.error)} detail className="mt-1.5" />
        </div>
      )}

      {job.output && <JobOutputSection job={job} kind={job.output.kind} size={job.output.size} />}
    </div>
  );
}

type OutputLoad = { status: "loading" } | { status: "ready"; output: JobOutput } | { status: "error"; error: IpcError };

function JobOutputSection({ job, kind, size }: { job: JobRecord; kind: JobOutput["kind"]; size: number }) {
  const notify = useToast();
  const titleId = useId();
  const commands = kind === "commands";
  const [load, setLoad] = useState<OutputLoad>({ status: "loading" });
  const save = useAction(async () => {
    const saved = await saveJobOutput(job.id);
    // The admin page only starts a browser download.
    if (saved && !serverMode) notify(t("jobOutputSaved"));
  });

  useEffect(() => {
    if (!commands) return;
    let active = true;
    jobOutput(job.id).then(
      (output) => {
        if (active) setLoad({ status: "ready", output });
      },
      (reason: unknown) => {
        if (active) setLoad({ status: "error", error: toIpcError(reason) });
      },
    );
    return () => {
      active = false;
      setLoad({ status: "loading" });
    };
    // The output is fixed once kept; a new size means a new output.
  }, [job.id, commands, size]);

  const text = load.status === "ready" ? load.output.text : undefined;

  return (
    <section aria-labelledby={titleId} className="flex flex-col gap-3 border-t border-line pt-5">
      <div className="flex flex-wrap items-start justify-between gap-x-4 gap-y-2">
        <div className="min-w-0 flex-1 basis-60">
          <h3 id={titleId} className="text-[13px] font-semibold text-fg">
            {t("jobOutputTitle")}
            <span className="ml-2 font-normal text-fg-muted tabular-nums">
              {t(`outputKind.${kind}`)} · {formatBytes(size)}
            </span>
          </h3>
          <p className="mt-0.5 text-xs leading-4 text-fg-subtle">{t("jobOutputHint")}</p>
        </div>
        <div className="flex items-center gap-2">
          {text !== undefined && <CopyButton text={text} />}
          <Button
            size="sm"
            icon={Download}
            busy={save.busy}
            onClick={() => {
              void save.run();
            }}
          >
            {t("save")}
          </Button>
        </div>
      </div>
      <ErrorMessage error={save.error} detail />

      {commands && load.status === "loading" && (
        <LoadingRegion>
          <div className="flex flex-col gap-2 rounded-lg border border-line bg-well p-4">
            <Skeleton className="h-3 w-2/3" />
            <Skeleton className="h-3 w-1/2" />
            <Skeleton className="h-3 w-3/5" />
          </div>
        </LoadingRegion>
      )}
      {commands && load.status === "error" && <ErrorMessage error={load.error} detail />}
      {text !== undefined && (
        <>
          <pre
            tabIndex={0}
            aria-labelledby={titleId}
            className="focus-ring max-h-72 overflow-auto rounded-lg border border-line bg-well px-4 py-3 font-mono text-xs leading-5 whitespace-pre text-fg"
          >
            {text}
          </pre>
          {load.status === "ready" && load.output.truncated && (
            <p className="text-xs leading-4 text-fg-subtle">{t("jobOutputTruncated")}</p>
          )}
        </>
      )}
    </section>
  );
}
