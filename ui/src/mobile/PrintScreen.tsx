import type { Agent, JobRecord, PrintAgentError, Printer } from "@oneosx/print-agent";
import { Cloud, EllipsisVertical, LogOut, Smartphone } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";

import { t } from "../i18n/mobile";
import { JobList } from "./JobList";
import { PrinterPicker } from "./PrinterPicker";
import { PrintForm } from "./PrintForm";
import { isUnauthorized } from "./session";
import { toneDot, type Tone } from "./styles";
import { BrandMark, LanguageControl, ThemeControl } from "./ui";

const SELECTED_PRINTER_KEY = "oneosx.printAgent.printer";
/** Jobs shown; the agent keeps more, but a phone only needs the recent ones. */
const MAX_JOBS = 50;

type Link = "connecting" | "live" | "reconnecting";

const LINK: Record<Link, { tone: Tone; label: "statusConnecting" | "statusLive" | "statusReconnecting" }> = {
  connecting: { tone: "neutral", label: "statusConnecting" },
  live: { tone: "success", label: "statusLive" },
  reconnecting: { tone: "warning", label: "statusReconnecting" },
};

interface PrintScreenProps {
  agent: Agent;
  deviceName: string | null;
  /** The agent rejected the token (`error`), or the user unpaired (no argument). */
  onSignOut: (error?: PrintAgentError) => void;
}

export function PrintScreen({ agent, deviceName, onSignOut }: PrintScreenProps) {
  const [printers, setPrinters] = useState<Printer[] | null>(null);
  /** `null` until the first job list arrives. */
  const [jobs, setJobs] = useState<JobRecord[] | null>(null);
  const [link, setLink] = useState<Link>("connecting");
  const [selectedId, setSelectedId] = useState<string | null>(readSelectedPrinter);

  /** Ends the session on a rejected token and returns true; other errors are the caller's. */
  const handleError = useCallback(
    (error: unknown): boolean => {
      if (!isUnauthorized(error)) return false;
      onSignOut(error as PrintAgentError);
      return true;
    },
    [onSignOut],
  );

  const addJobs = useCallback((records: JobRecord[]) => {
    setJobs((current) => mergeJobs(current ?? [], records));
  }, []);

  useEffect(() => {
    let active = true;
    const unsubscribe = agent.subscribe({
      printers: (list) => {
        setPrinters(list);
        setLink("live");
      },
      job: (record) => {
        addJobs([record]);
        setLink("live");
      },
      error: (error) => {
        if (!handleError(error)) setLink("reconnecting");
      },
    });
    // The stream sends printers right after connecting; these calls cover a
    // stream that cannot connect and the jobs from before this page opened.
    agent.printers().then(
      (list) => {
        if (active) setPrinters((current) => current ?? list);
      },
      (error: unknown) => {
        if (active && !handleError(error)) setLink("reconnecting");
      },
    );
    agent.jobs().then(
      (records) => {
        if (active) addJobs(records);
      },
      (error: unknown) => {
        if (active && !handleError(error)) setJobs((current) => current ?? []);
      },
    );
    return () => {
      active = false;
      unsubscribe();
    };
  }, [agent, addJobs, handleError]);

  const selected =
    printers?.find((printer) => printer.id === selectedId) ??
    printers?.find((printer) => printer.isDefault) ??
    printers?.[0];

  const select = (id: string) => {
    setSelectedId(id);
    try {
      localStorage.setItem(SELECTED_PRINTER_KEY, id);
    } catch {
      // Storage unavailable: remembered for this visit only.
    }
  };

  return (
    <div className="mx-auto flex min-h-dvh max-w-xl flex-col">
      <header className="sticky top-0 z-20 border-b border-line bg-canvas/85 pt-[env(safe-area-inset-top)] backdrop-blur-xl backdrop-saturate-150">
        <div className="flex h-14 items-center gap-3 px-4">
          <BrandMark />
          <div className="min-w-0 flex-1">
            <h1 className="truncate text-[17px] leading-tight font-semibold tracking-tight">{t("appName")}</h1>
            <p role="status" className="mt-0.5 flex items-center gap-1.5 text-[13px] leading-none text-fg-muted">
              <span className="relative flex size-2">
                {link === "live" && (
                  <span className="absolute inset-0 rounded-full bg-success-dot opacity-60 motion-safe:animate-ping [animation-iteration-count:2]" />
                )}
                <span className={`relative size-2 rounded-full ${toneDot[LINK[link].tone]}`} />
              </span>
              {t(LINK[link].label)}
            </p>
          </div>
          <HeaderMenu
            deviceName={deviceName}
            relayed={agent.endpoint.startsWith("relay:")}
            onUnpair={() => { onSignOut(); }}
          />
        </div>
      </header>

      <main className="flex flex-col gap-4 px-4 pt-4 pb-[calc(7rem+env(safe-area-inset-bottom))]">
        <PrinterPicker printers={printers} selectedId={selected?.id ?? null} onSelect={select} />
        <PrintForm
          agent={agent}
          printer={selected}
          onQueued={(record) => {
            addJobs([record]);
          }}
          onError={handleError}
        />
        <JobList agent={agent} jobs={jobs} onUpdated={addJobs} onError={handleError} />
      </main>
    </div>
  );
}

interface HeaderMenuProps {
  deviceName: string | null;
  /** Connected through the agent's cloud relay (`relay:<agent id>`). */
  relayed: boolean;
  onUnpair: () => void;
}

function HeaderMenu({ deviceName, relayed, onUnpair }: HeaderMenuProps) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const buttonRef = useRef<HTMLButtonElement>(null);

  // Closes on Escape and on any tap outside. (The header's backdrop blur makes
  // it the containing block of fixed children, so a full-screen scrim inside
  // it would not cover the page.)
  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setOpen(false);
      buttonRef.current?.focus();
    };
    const onPointer = (event: PointerEvent) => {
      if (event.target instanceof Node && rootRef.current?.contains(event.target)) return;
      setOpen(false);
    };
    window.addEventListener("keydown", onKey);
    document.addEventListener("pointerdown", onPointer);
    return () => {
      window.removeEventListener("keydown", onKey);
      document.removeEventListener("pointerdown", onPointer);
    };
  }, [open]);

  return (
    <div ref={rootRef} className="relative">
      <button
        ref={buttonRef}
        type="button"
        aria-label={t("menu")}
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={() => {
          setOpen((value) => !value);
        }}
        className={`-mr-2 inline-flex size-11 items-center justify-center rounded-xl text-fg-muted transition duration-150 focus-visible:outline-2 focus-visible:outline-accent active:bg-sunken motion-safe:active:scale-95 ${open ? "bg-sunken text-fg" : ""}`}
      >
        <EllipsisVertical aria-hidden className="size-5" />
      </button>
      {open && (
        <div
          role="dialog"
          aria-label={t("menu")}
          className="absolute top-full right-0 z-40 mt-2 w-72 origin-top-right rounded-2xl border border-line bg-raised p-2 shadow-float motion-safe:animate-pop"
        >
          {deviceName && (
            <div className="flex items-center gap-3 px-2.5 pt-1.5 pb-3">
              <span className="inline-flex size-9 items-center justify-center rounded-xl bg-sunken text-fg-muted">
                <Smartphone aria-hidden className="size-[18px]" />
              </span>
              <span className="min-w-0 flex-1 truncate text-[15px] font-medium">{deviceName}</span>
            </div>
          )}
          {relayed && (
            <p className="flex items-center gap-2 px-2.5 pb-3 text-[13px] text-fg-muted">
              <Cloud aria-hidden className="size-4 shrink-0" />
              {t("viaRelay")}
            </p>
          )}
          <div className="px-1 pb-2">
            <p className="px-1.5 pb-2 text-[13px] font-medium text-fg-subtle">{t("appearance")}</p>
            <ThemeControl />
            <p className="px-1.5 pt-3 pb-2 text-[13px] font-medium text-fg-subtle">{t("language")}</p>
            <LanguageControl />
          </div>
          <div className="mx-1 border-t border-line" />
          <button
            type="button"
            onClick={() => {
              if (window.confirm(t("unpairConfirm"))) onUnpair();
            }}
            className="mt-1 flex min-h-11 w-full items-center gap-3 rounded-xl px-2.5 text-[15px] font-medium text-danger transition duration-150 focus-visible:outline-2 focus-visible:outline-accent active:bg-danger-dot/10"
          >
            <LogOut aria-hidden className="size-[18px]" />
            {t("unpair")}
          </button>
        </div>
      )}
    </div>
  );
}

function readSelectedPrinter(): string | null {
  try {
    return localStorage.getItem(SELECTED_PRINTER_KEY);
  } catch {
    return null;
  }
}

/** Merges by id, keeping the most recently updated record; newest job first. */
function mergeJobs(current: JobRecord[], incoming: JobRecord[]): JobRecord[] {
  const byId = new Map(current.map((record) => [record.id, record]));
  for (const record of incoming) {
    const known = byId.get(record.id);
    if (!known || Date.parse(record.updatedAt) >= Date.parse(known.updatedAt)) byId.set(record.id, record);
  }
  return [...byId.values()]
    .sort((a, b) => Date.parse(b.createdAt) - Date.parse(a.createdAt))
    .slice(0, MAX_JOBS);
}
