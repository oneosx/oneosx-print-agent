import type { Agent, JobRecord, JobState } from "@oneosx/print-agent";
import { Ban, Check, CheckCheck, CircleX, Clock, Inbox, LoaderCircle, TimerOff, type LucideIcon } from "lucide-react";
import { useState } from "react";

import { errorText } from "../i18n/errors";
import { lang } from "../i18n/index";
import { t } from "../i18n/mobile";
import { errorMessage } from "./session";
import { buttonSecondary, card, cardHeader, cardTitle, skeleton, toneBadge, toneText, type Tone } from "./styles";
import { EmptyState } from "./ui";

const STATE_LOOK: Record<JobState, { tone: Tone; icon: LucideIcon }> = {
  queued: { tone: "neutral", icon: Clock },
  sending: { tone: "accent", icon: LoaderCircle },
  submitted: { tone: "success", icon: Check },
  printed: { tone: "success", icon: CheckCheck },
  failed: { tone: "danger", icon: CircleX },
  canceled: { tone: "warning", icon: Ban },
  expired: { tone: "warning", icon: TimerOff },
};

const timeFormat = new Intl.DateTimeFormat(lang, {
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hourCycle: "h23",
});

interface JobListProps {
  agent: Agent;
  /** `null` while loading. */
  jobs: JobRecord[] | null;
  onUpdated: (records: JobRecord[]) => void;
  /** Returns true when the error was handled globally (e.g. the token was revoked). */
  onError: (error: unknown) => boolean;
}

export function JobList({ agent, jobs, onUpdated, onError }: JobListProps) {
  const [canceling, setCanceling] = useState<ReadonlySet<string>>(new Set());
  const [cancelErrors, setCancelErrors] = useState<Readonly<Record<string, string>>>({});

  const cancel = async (id: string) => {
    setCanceling((current) => new Set(current).add(id));
    setCancelErrors((current) => Object.fromEntries(Object.entries(current).filter(([key]) => key !== id)));
    try {
      const job = await agent.job(id);
      onUpdated([await job.cancel()]);
    } catch (error) {
      if (!onError(error)) setCancelErrors((current) => ({ ...current, [id]: errorMessage(error) }));
    } finally {
      setCanceling((current) => {
        const next = new Set(current);
        next.delete(id);
        return next;
      });
    }
  };

  return (
    <section className={card} aria-labelledby="jobs-title" aria-busy={jobs === null}>
      <div className={cardHeader}>
        <h2 id="jobs-title" className={cardTitle}>
          {t("myJobs")}
        </h2>
      </div>
      {jobs === null ? (
        <div className="divide-y divide-line px-4 pb-1">
          {[0, 1, 2].map((row) => (
            <div key={row} className="flex items-center gap-3 py-3.5">
              <div className={`${skeleton} size-9 rounded-full`} />
              <div className="flex-1 space-y-2">
                <div className={`${skeleton} h-4 w-1/2 rounded-md`} />
                <div className={`${skeleton} h-3 w-3/4 rounded-md`} />
              </div>
            </div>
          ))}
        </div>
      ) : jobs.length === 0 ? (
        <EmptyState icon={Inbox} title={t("noJobs")} hint={t("noJobsHint")} />
      ) : (
        <ul className="divide-y divide-line px-4 pb-1">
          {jobs.map((job) => {
            const { tone, icon: Icon } = STATE_LOOK[job.state];
            const busy = canceling.has(job.id);
            const cancelError = cancelErrors[job.id];
            return (
              <li key={job.id} className="py-3.5">
                <div className="flex items-center gap-3">
                  <span
                    aria-hidden
                    className={`inline-flex size-9 shrink-0 items-center justify-center rounded-full ring-1 ring-inset ${toneBadge[tone]}`}
                  >
                    <Icon
                      className={`size-[18px] ${job.state === "sending" ? "animate-spin" : ""}`}
                      strokeWidth={2.25}
                    />
                  </span>
                  <div className="min-w-0 flex-1">
                    <p className="truncate text-[15px] font-semibold text-fg">{job.documentName}</p>
                    <p className="mt-0.5 flex min-w-0 items-center gap-1.5 text-[13px] text-fg-muted">
                      <time dateTime={job.createdAt} className="shrink-0 tabular-nums">
                        {timeFormat.format(new Date(job.createdAt))}
                      </time>
                      <span aria-hidden>·</span>
                      <span className="truncate">{job.printerName}</span>
                      <span aria-hidden>·</span>
                      <span className="shrink-0 tabular-nums">{t("copiesCount", { count: job.copies })}</span>
                    </p>
                  </div>
                  <span role="status" className={`shrink-0 text-[13px] font-semibold ${toneText[tone]}`}>
                    {t(`job.${job.state}`)}
                  </span>
                </div>
                {/* A plain user cancel needs no reason beyond the state itself. */}
                {job.error && job.error.code !== "job_canceled" && (
                  <p className="mt-2 ml-12 text-[13px] leading-snug text-danger">
                    {errorText(job.error.code, job.error.message)}
                  </p>
                )}
                {cancelError !== undefined && (
                  <p role="alert" className="mt-2 ml-12 text-[13px] leading-snug text-danger">
                    {cancelError}
                  </p>
                )}
                {job.state === "queued" && (
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => {
                      void cancel(job.id);
                    }}
                    className={`${buttonSecondary} mt-2.5 ml-12 px-3.5 text-sm`}
                  >
                    {busy && <LoaderCircle aria-hidden className="size-4 animate-spin" />}
                    {t("cancelJob")}
                  </button>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}
