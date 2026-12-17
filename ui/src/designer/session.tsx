// Design requests from web pages (`agent.design()` in the JS SDK): the page
// asks, the designer opens its template, and "save and return" hands the
// result back. The local draft is set aside meanwhile and restored after.

import { Globe } from "lucide-react";
import { useCallback, useEffect, useRef, useState, type Dispatch } from "react";

import {
  finishDesign,
  getDesignRequest,
  onAgentEvent,
  toIpcError,
  type DesignRequest,
  type IpcError,
  type UnlistenFn,
} from "../api";
import { useToast } from "../desktop/toast";
import { Button, Dialog, ErrorMessage } from "../desktop/ui";
import { t } from "../i18n/designer";
import { emptyTemplate, loadDraft, saveDraft, type DesignerAction, type DesignerState } from "./state";

export interface DesignSession {
  request: DesignRequest;
  busy: boolean;
  error: IpcError | null;
}

export interface DesignSessionControls {
  session: DesignSession | null;
  /** A request waiting for the user to set the current draft aside. */
  pending: DesignRequest | null;
  start: (request: DesignRequest) => void;
  decline: (request: DesignRequest) => void;
  save: () => void;
  cancel: () => void;
}

export function useDesignSession(state: DesignerState, dispatch: Dispatch<DesignerAction>): DesignSessionControls {
  const toast = useToast();
  const [session, setSession] = useState<DesignSession | null>(null);
  const [pending, setPending] = useState<DesignRequest | null>(null);
  // Event handlers outlive renders; they read the latest values from here.
  const latest = useRef({ state, session, pending });
  useEffect(() => {
    latest.current = { state, session, pending };
  });
  /** A `designEnded` that arrived while this window was answering. */
  const endedWhileBusy = useRef<string | null>(null);

  const start = useCallback(
    (request: DesignRequest) => {
      // The draft stops autosaving during the session; keep its latest edits.
      const current = latest.current.state;
      if (latest.current.session === null) {
        saveDraft({ template: current.template, sampleText: current.sampleText, dirty: current.dirty });
      }
      dispatch({ type: "load", template: request.template ?? emptyTemplate(), sample: request.data ?? {} });
      const next = { request, busy: false, error: null };
      latest.current.session = next;
      setSession(next);
      setPending(null);
    },
    [dispatch],
  );

  /** Ends the session on screen and brings the draft back. */
  const end = useCallback(
    (id: string, message: string) => {
      if (latest.current.session?.request.id !== id) return;
      latest.current.session = null;
      setSession(null);
      const draft = loadDraft();
      dispatch(
        draft
          ? { type: "load", template: draft.template, sampleText: draft.sampleText, dirty: draft.dirty }
          : { type: "load", template: emptyTemplate() },
      );
      toast(message);
    },
    [dispatch, toast],
  );

  useEffect(() => {
    let disposed = false;
    let unlisten: UnlistenFn | null = null;

    const requested = (request: DesignRequest) => {
      const { session: open, state: current } = latest.current;
      if (open?.request.id === request.id) return;
      // Ask first when there is a draft worth setting aside.
      if (open === null && (current.dirty || current.template.elements.length > 0)) setPending(request);
      else start(request);
    };

    void onAgentEvent((event) => {
      if (event.type === "designRequested") {
        requested(event.request);
      } else if (event.type === "designEnded") {
        if (latest.current.pending?.id === event.id) setPending(null);
        // While this window answers, the answer's own result ends the session.
        if (latest.current.session?.busy === true) endedWhileBusy.current = event.id;
        else end(event.id, t("sessionEnded"));
      }
    })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
        return getDesignRequest();
      })
      .then((request) => {
        if (!disposed && request) requested(request);
      })
      .catch((reason: unknown) => {
        // The store reports a broken event stream; designing just does not start.
        console.warn("design requests unavailable", reason);
      });

    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [start, end]);

  const answer = useCallback(
    (save: boolean) => {
      const open = latest.current.session;
      if (!open || open.busy) return;
      const { id } = open.request;
      const busy = { ...open, busy: true, error: null };
      latest.current.session = busy;
      setSession(busy);
      finishDesign(id, save ? latest.current.state.template : null).then(
        () => {
          end(id, save ? t("sessionSaved") : t("sessionCanceled"));
        },
        (reason: unknown) => {
          // An invalid template keeps the session open to fix it.
          const error = toIpcError(reason);
          if (endedWhileBusy.current === id) {
            // The page went away meanwhile; there is nothing left to answer.
            end(id, t("sessionEnded"));
          } else if (latest.current.session?.request.id === id) {
            const failed = { ...open, busy: false, error };
            latest.current.session = failed;
            setSession(failed);
          }
        },
      );
    },
    [end],
  );

  return {
    session,
    pending,
    start,
    decline: (request) => {
      setPending(null);
      finishDesign(request.id, null).catch((reason: unknown) => {
        // Already ended by the page; nothing to tell the user.
        console.warn("declining the design request failed", reason);
      });
    },
    save: () => {
      answer(true);
    },
    cancel: () => {
      answer(false);
    },
  };
}

function sessionTitle(request: DesignRequest): string {
  return request.title
    ? t("sessionTitleNamed", { origin: request.origin, title: request.title })
    : t("sessionTitle", { origin: request.origin });
}

export function SessionBanner({ controls }: { controls: DesignSessionControls }) {
  const { session } = controls;
  if (!session) return null;
  return (
    <div className="shrink-0 border-b border-accent-line bg-accent-soft px-4 py-2.5">
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
        <Globe className="size-4 shrink-0 text-accent-text" strokeWidth={1.9} aria-hidden />
        <div className="min-w-0 flex-1">
          <p className="truncate text-[13px] font-medium text-fg">{sessionTitle(session.request)}</p>
          <p className="truncate text-xs text-fg-muted">{t("sessionHint")}</p>
        </div>
        <div className="flex shrink-0 items-center gap-2">
          <Button size="sm" disabled={session.busy} onClick={controls.cancel}>
            {t("sessionCancel")}
          </Button>
          <Button size="sm" variant="primary" busy={session.busy} onClick={controls.save}>
            {t("sessionSave")}
          </Button>
        </div>
      </div>
      <ErrorMessage error={session.error} detail className="mt-2 pl-8" />
    </div>
  );
}

/** Asks before a design request sets the current draft aside. */
export function SessionAsk({ controls }: { controls: DesignSessionControls }) {
  const { pending } = controls;
  return (
    <Dialog
      open={pending !== null}
      onClose={() => {
        if (pending) controls.decline(pending);
      }}
      title={t("sessionAskTitle")}
      description={pending ? t("sessionAskText", { origin: pending.origin }) : undefined}
      icon={Globe}
      size="sm"
      footer={
        pending && (
          <>
            <Button
              onClick={() => {
                controls.decline(pending);
              }}
            >
              {t("sessionDecline")}
            </Button>
            <Button
              data-autofocus
              variant="primary"
              onClick={() => {
                controls.start(pending);
              }}
            >
              {t("sessionStart")}
            </Button>
          </>
        )
      }
    >
      {pending?.title && <p className="text-sm font-medium text-fg">{pending.title}</p>}
    </Dialog>
  );
}
