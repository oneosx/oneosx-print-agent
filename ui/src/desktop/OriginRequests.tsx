// Global prompt for websites asking to print (`POST /authorize`). The agent
// holds each request for up to 120 s; it resolves when answered here, on
// timeout, or elsewhere (`originRequestResolved`).

import { Globe, ShieldAlert } from "lucide-react";
import { useState } from "react";

import type { OriginRequest } from "../api";
import { t } from "../i18n/desktop";
import { formatTimestamp } from "./format";
import { useAction, useNow } from "./hooks";
import { useStore } from "./store";
import { Button, Dialog, ErrorMessage } from "./ui";

export function OriginRequests() {
  const { state } = useStore();
  // Requests the user put off with Esc; a new request opens the prompt again.
  const [deferred, setDeferred] = useState<ReadonlySet<string>>(() => new Set());
  const open = state.requests.some((r) => !deferred.has(r.id));

  return (
    <>
      {!open && state.requests.length > 0 && (
        <div className="flex items-center gap-3 border-b border-warning-line bg-warning-soft px-6 py-2 text-sm text-fg md:px-10">
          <ShieldAlert className="size-4 shrink-0 text-warning" aria-hidden />
          <span className="flex-1 tabular-nums">{t("pendingRequests", { count: state.requests.length })}</span>
          <Button
            size="sm"
            onClick={() => {
              setDeferred(new Set());
            }}
          >
            {t("review")}
          </Button>
        </div>
      )}
      <Dialog
        open={open}
        onClose={() => {
          setDeferred(new Set(state.requests.map((r) => r.id)));
        }}
        icon={Globe}
        tone="warning"
        title={t("originRequestTitle")}
        description={t("originRequestDescription")}
      >
        <ul className="flex flex-col gap-3">
          {state.requests.map((request, index) => (
            <RequestItem key={request.id} request={request} first={index === 0} />
          ))}
        </ul>
      </Dialog>
    </>
  );
}

function RequestItem({ request, first }: { request: OriginRequest; first: boolean }) {
  const { actions } = useStore();
  const now = useNow(30_000);
  const answer = useAction(actions.answerOriginRequest);

  return (
    <li className="rounded-xl border border-line bg-well p-4">
      <p className="font-mono text-[17px] leading-6 font-semibold break-all text-fg">{request.origin}</p>
      <p className="mt-1 text-xs text-fg-subtle tabular-nums">
        {t("originRequestedAt", { time: formatTimestamp(request.requestedAt, now) })}
      </p>
      <ErrorMessage error={answer.error} className="mt-3" />
      <div className="mt-4 flex justify-end gap-2">
        <Button
          disabled={answer.busy}
          // Enter must never approve by accident.
          {...(first ? { "data-autofocus": true } : {})}
          onClick={() => {
            void answer.run(request.id, false);
          }}
        >
          {t("deny")}
        </Button>
        <Button
          variant="primary"
          busy={answer.busy}
          onClick={() => {
            void answer.run(request.id, true);
          }}
        >
          {t("allow")}
        </Button>
      </div>
    </li>
  );
}
