// Preview and print of the template being designed, on a chosen printer
// with the sample data. Both go through the agent exactly like a job from a
// web page, so the preview is what the printer will get.

import { Eye, Printer as PrinterIcon } from "lucide-react";
import { useEffect, useMemo, useState } from "react";

import {
  previewJob,
  submitJob,
  toIpcError,
  type IpcError,
  type JobRequest,
  type PreviewResult,
  type Printer,
  type PrintTemplate,
} from "../api";
import { useStore } from "../desktop/store";
import { useToast } from "../desktop/toast";
import { Badge, Button, Dialog, ErrorMessage, Select, Skeleton, type SelectOption } from "../desktop/ui";
import { t } from "../i18n/designer";
import { COMPACT_SELECT, NumberInput, Prop } from "./controls";
import { sampleRecord, useDesigner } from "./state";

/** Pages rendered in the preview; `totalPages` tells how many the job has. */
const PREVIEW_PAGES = 10;
const MAX_COPIES = 999;

const PRINTER_KEY = "oneosx.designer.printer";

type DataChoice = "all" | "first" | "none";

function storedPrinter(): string | null {
  try {
    return localStorage.getItem(PRINTER_KEY);
  } catch {
    return null;
  }
}

function storePrinter(id: string): void {
  try {
    localStorage.setItem(PRINTER_KEY, id);
  } catch {
    // Not remembered; the default printer is preselected next time.
  }
}

/** The remembered printer if it still exists, else the default one, else the first. */
function initialPrinter(printers: readonly Printer[]): string | null {
  const stored = storedPrinter();
  return (
    printers.find((p) => p.id === stored)?.id ?? printers.find((p) => p.isDefault)?.id ?? printers[0]?.id ?? null
  );
}

function jobRequest(template: PrintTemplate, sample: unknown, data: DataChoice, printer: string, copies = 1): JobRequest {
  const request: JobRequest = {
    printer,
    documentName: template.name ?? t("untitled"),
    content:
      data === "none"
        ? { type: "template", template }
        : { type: "template", template, data: data === "first" ? sampleRecord(sample) : sample },
  };
  if (copies > 1) request.copies = copies;
  return request;
}

type Mode = "preview" | "print" | null;

/**
 * Preview and print share one dialog. It stays mounted (closed while `mode`
 * is null) so the native dialog only ever opens from an effect, never during
 * its first render.
 */
export function JobDialog({ mode, onClose }: { mode: Mode; onClose: () => void }) {
  const { state } = useDesigner();
  const { state: store } = useStore();
  const toast = useToast();
  const { printers } = store;
  const [chosen, setChosen] = useState<string | null>(null);
  const printer = printers.some((p) => p.id === chosen) ? chosen : initialPrinter(printers);
  const records = Array.isArray(state.sample) ? state.sample.length : null;
  const [data, setData] = useState<DataChoice>("all");
  const [copies, setCopies] = useState(1);
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState<IpcError | null>(null);
  // Every opening starts fresh.
  const [wasOpen, setWasOpen] = useState(mode !== null);
  const open = mode !== null;
  if (open !== wasOpen) {
    setWasOpen(open);
    if (open) {
      setData("all");
      setCopies(1);
      setSending(false);
      setSendError(null);
    }
  }

  const preview = mode === "preview";
  const dataOptions: SelectOption<DataChoice>[] =
    records === null
      ? [
          { value: "all", label: t("dataSample") },
          { value: "none", label: t("dataNone") },
        ]
      : [
          { value: "all", label: t("dataAll", { count: records }) },
          { value: "first", label: t("dataFirst") },
          { value: "none", label: t("dataNone") },
        ];
  const blocked = state.sampleError && data !== "none";

  const request = useMemo(
    () => (printer === null || blocked ? null : jobRequest(state.template, state.sample, data, printer)),
    [printer, blocked, state.template, state.sample, data],
  );

  const print = () => {
    if (printer === null || blocked) return;
    setSending(true);
    setSendError(null);
    submitJob(jobRequest(state.template, state.sample, data, printer, copies)).then(
      (job) => {
        setSending(false);
        toast(t("printSent", { printer: job.printerName }));
        onClose();
      },
      (reason: unknown) => {
        setSending(false);
        setSendError(toIpcError(reason));
      },
    );
  };

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={preview ? t("previewTitle") : t("printTitle")}
      icon={preview ? Eye : PrinterIcon}
      size={preview ? "lg" : "sm"}
      dismissible={!sending}
      footer={
        <>
          <Button onClick={onClose} disabled={sending}>
            {t("close")}
          </Button>
          <Button
            variant="primary"
            icon={PrinterIcon}
            busy={sending}
            disabled={printer === null || blocked}
            onClick={print}
          >
            {t("print")}
          </Button>
        </>
      }
    >
      {mode && (
        <div className="flex flex-col gap-4">
          <div className={`grid gap-3 ${preview ? "sm:grid-cols-2" : ""}`}>
            <Prop label={t("printer")}>
              {(id) =>
                printers.length === 0 ? (
                  <p id={id} className="flex h-8 items-center text-[13px] text-fg-muted">
                    {t("noPrinters")}
                  </p>
                ) : (
                  <Select
                    id={id}
                    className={COMPACT_SELECT}
                    value={printer ?? ""}
                    options={printers.map((p) => ({ value: p.id, label: p.name }))}
                    onChange={(value) => {
                      setChosen(value);
                      storePrinter(value);
                    }}
                  />
                )
              }
            </Prop>
            <Prop label={t("dataLabel")}>
              {(id) => (
                <Select
                  id={id}
                  className={COMPACT_SELECT}
                  value={data === "first" && records === null ? "all" : data}
                  options={dataOptions}
                  onChange={setData}
                />
              )}
            </Prop>
            {!preview && (
              <Prop label={t("copies")} className="w-28">
                {(id) => <NumberInput id={id} value={copies} min={1} max={MAX_COPIES} step={1} onChange={setCopies} />}
              </Prop>
            )}
          </div>
          {blocked && (
            <p role="alert" className="text-sm text-danger">
              {t("sampleInvalidPrint")}
            </p>
          )}
          {preview && request && <PreviewPages request={request} />}
          <ErrorMessage error={sendError} detail />
        </div>
      )}
    </Dialog>
  );
}

function PreviewPages({ request }: { request: JobRequest }) {
  const [result, setResult] = useState<{
    request: JobRequest;
    preview: PreviewResult | null;
    error: IpcError | null;
  } | null>(null);

  useEffect(() => {
    let current = true;
    previewJob(request, PREVIEW_PAGES).then(
      (preview) => {
        if (current) setResult({ request, preview, error: null });
      },
      (reason: unknown) => {
        if (current) setResult({ request, preview: null, error: toIpcError(reason) });
      },
    );
    return () => {
      current = false;
    };
  }, [request]);

  if (result?.request !== request) {
    return (
      <div role="status" aria-busy="true" className="flex flex-col items-center gap-3 py-4">
        <span className="sr-only">{t("previewing")}</span>
        <Skeleton className="aspect-[2/3] w-56" />
      </div>
    );
  }
  if (result.error) return <ErrorMessage error={result.error} detail />;
  const preview = result.preview;
  if (!preview) return null;
  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2 text-xs text-fg-muted">
        {preview.exact ? (
          <span title={t("exactHint")}>
            <Badge tone="success" dot>
              {t("exact")}
            </Badge>
          </span>
        ) : (
          <span title={t("approxHint")}>
            <Badge tone="neutral" dot>
              {t("approx")}
            </Badge>
          </span>
        )}
        <span>{t("pageCount", { total: preview.totalPages })}</span>
        {preview.pages.length < preview.totalPages && (
          <span>· {t("pagesShown", { shown: preview.pages.length })}</span>
        )}
        <span className="ml-auto tabular-nums">{preview.dpi} dpi</span>
      </div>
      <p className="-mt-1 text-xs text-fg-subtle">{preview.exact ? t("exactHint") : t("approxHint")}</p>
      <ol className="flex max-h-[60vh] flex-col items-center gap-4 overflow-y-auto rounded-xl border border-line bg-surface-2 p-4 dark:bg-well">
        {preview.pages.map((page, index) => (
          <li key={index} className="flex w-full flex-col items-center gap-1.5">
            <img
              src={`data:image/png;base64,${page.png}`}
              alt={t("pageNumber", { n: index + 1 })}
              width={page.widthPx}
              height={page.heightPx}
              style={{
                // Physical size at 96 css px per inch, shrunk to fit.
                width: `${String(page.widthMm)}mm`,
                imageRendering: preview.exact ? "pixelated" : "auto",
              }}
              className="h-auto max-w-full bg-white shadow-[0_1px_3px_rgb(0_0_0/0.18)]"
            />
            <span className="text-xs text-fg-subtle tabular-nums">
              {t("pageNumber", { n: index + 1 })} · {page.widthMm} × {page.heightMm} mm
            </span>
          </li>
        ))}
      </ol>
    </div>
  );
}
