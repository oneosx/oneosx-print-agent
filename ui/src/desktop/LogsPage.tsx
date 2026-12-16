import { ArrowDown, ScrollText } from "lucide-react";
import { useLayoutEffect, useRef, useState } from "react";

import type { LogLevel } from "../api";
import { t } from "../i18n/desktop";
import { formatLogTime } from "./format";
import { useStore } from "./store";
import { Button, EmptyState, LoadError, LoadingRegion, PageHeader, Select, Skeleton } from "./ui";

const LEVELS: readonly LogLevel[] = ["error", "warn", "info", "debug"];

const SEVERITY: Record<LogLevel, number> = { error: 0, warn: 1, info: 2, debug: 3 };

const LEVEL_CLASS: Record<LogLevel, string> = {
  error: "text-danger",
  warn: "text-warning",
  info: "text-info",
  debug: "text-fg-subtle",
};

/** Distance from the bottom, in px, that still counts as following the tail. */
const FOLLOW_SLACK = 24;

export function LogsPage() {
  const { state } = useStore();
  const [minimum, setMinimum] = useState<LogLevel>("info");
  const [following, setFollowing] = useState(true);
  const scroller = useRef<HTMLDivElement>(null);

  const lines = state.logs.filter((line) => SEVERITY[line.level] <= SEVERITY[minimum]);

  useLayoutEffect(() => {
    const element = scroller.current;
    if (following && element) element.scrollTop = element.scrollHeight;
  }, [state.logs, minimum, following]);

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <PageHeader
        title={t("pageLogs")}
        description={t("logsDescription")}
        actions={
          <Select
            aria-label={t("logsFilter")}
            className="w-40"
            value={minimum}
            onChange={(e) => {
              const next = LEVELS.find((level) => level === e.target.value);
              if (next) setMinimum(next);
            }}
          >
            {LEVELS.map((level) => (
              <option key={level} value={level}>
                {t(`logFilter.${level}`)}
              </option>
            ))}
          </Select>
        }
      />

      {state.logsLoad.status === "loading" && (
        <LoadingRegion>
          <div className="flex flex-col gap-2.5 rounded-xl border border-line bg-surface p-4 elevation-card">
            {["w-3/4", "w-1/2", "w-5/6", "w-2/5", "w-2/3"].map((width) => (
              <Skeleton key={width} className={`h-3.5 ${width}`} />
            ))}
          </div>
        </LoadingRegion>
      )}
      {state.logsLoad.status === "error" && <LoadError error={state.logsLoad.error} />}
      {state.logsLoad.status === "ready" && state.logs.length === 0 && (
        <EmptyState icon={ScrollText} title={t("logsEmpty")} />
      )}
      {state.logsLoad.status === "ready" && state.logs.length > 0 && (
        <div className="relative flex min-h-64 flex-1 flex-col">
          <div
            ref={scroller}
            tabIndex={0}
            role="log"
            aria-label={t("pageLogs")}
            onScroll={(event) => {
              const element = event.currentTarget;
              const atBottom = element.scrollHeight - element.scrollTop - element.clientHeight <= FOLLOW_SLACK;
              if (atBottom !== following) setFollowing(atBottom);
            }}
            className="focus-ring min-h-0 flex-1 overflow-auto rounded-xl border border-line bg-well py-2 font-mono text-xs leading-5 elevation-card"
          >
            {lines.length === 0 ? (
              <p className="px-4 py-8 text-center font-sans text-sm text-fg-muted">{t("logsEmptyFiltered")}</p>
            ) : (
              <ol>
                {lines.map((line, index) => (
                  <li
                    // Lines carry no id; position is stable between appends.
                    key={index}
                    className="flex gap-3 px-4 py-px transition-colors duration-100 hover:bg-surface-2/70"
                  >
                    <span className="shrink-0 text-fg-subtle tabular-nums">{formatLogTime(line.time)}</span>
                    <span className={`w-10 shrink-0 font-semibold uppercase ${LEVEL_CLASS[line.level]}`}>
                      {line.level}
                    </span>
                    <span className="max-w-40 shrink-0 truncate text-fg-subtle max-lg:hidden" title={line.target}>
                      {line.target}
                    </span>
                    <span className="min-w-0 flex-1 break-words whitespace-pre-wrap text-fg">{line.message}</span>
                  </li>
                ))}
              </ol>
            )}
          </div>
          {!following && (
            <div className="pointer-events-none absolute inset-x-0 bottom-4 flex justify-center">
              <Button
                size="sm"
                icon={ArrowDown}
                className="pointer-events-auto animate-toast-in rounded-full elevation-pop"
                onClick={() => {
                  setFollowing(true);
                }}
              >
                {t("jumpToLatest")}
              </Button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
