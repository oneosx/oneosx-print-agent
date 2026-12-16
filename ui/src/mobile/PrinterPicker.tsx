import type { Printer, PrinterState } from "@oneosx/print-agent";
import { Printer as PrinterIcon } from "lucide-react";

import { t } from "../i18n/mobile";
import { card, cardHeader, cardTitle, skeleton, tile, toneBadge, toneDot, toneText, type Tone } from "./styles";
import { EmptyState } from "./ui";

const STATE_TONE: Record<PrinterState, Tone> = {
  ready: "success",
  busy: "accent",
  paused: "warning",
  offline: "neutral",
  error: "danger",
  unknown: "neutral",
};

interface PrinterPickerProps {
  /** `null` while loading. */
  printers: Printer[] | null;
  selectedId: string | null;
  onSelect: (id: string) => void;
}

export function PrinterPicker({ printers, selectedId, onSelect }: PrinterPickerProps) {
  return (
    <section className={card} aria-labelledby="printers-title" aria-busy={printers === null}>
      <div className={cardHeader}>
        <h2 id="printers-title" className={cardTitle}>
          {t("printers")}
        </h2>
      </div>
      {printers === null ? (
        <div className="flex flex-col gap-2 px-3 pb-3">
          {[0, 1].map((row) => (
            <div key={row} className="flex min-h-16 items-center gap-3 rounded-xl border border-line px-3.5">
              <div className="flex-1 space-y-2">
                <div className={`${skeleton} h-4 w-2/5 rounded-md`} />
                <div className={`${skeleton} h-3 w-3/5 rounded-md`} />
              </div>
              <div className={`${skeleton} size-5 rounded-full`} />
            </div>
          ))}
        </div>
      ) : printers.length === 0 ? (
        <EmptyState icon={PrinterIcon} title={t("noPrinters")} hint={t("noPrintersHint")} />
      ) : (
        <div role="radiogroup" aria-labelledby="printers-title" className="flex flex-col gap-2 px-3 pb-3">
          {printers.map((printer) => {
            const checked = printer.id === selectedId;
            const tone = STATE_TONE[printer.status.state];
            const details = printer.status.details ?? [];
            const spooled = printer.status.spoolerJobs ?? 0;
            return (
              <button
                key={printer.id}
                type="button"
                role="radio"
                aria-checked={checked}
                onClick={() => {
                  onSelect(printer.id);
                }}
                className={`flex min-h-16 w-full items-center gap-3 px-3.5 py-3 ${tile(checked)}`}
              >
                <span className="min-w-0 flex-1">
                  <span className="flex items-center gap-2">
                    <span className="truncate text-base font-semibold text-fg">{printer.name}</span>
                    {printer.isDefault && (
                      <span className={`shrink-0 rounded-full px-2 py-0.5 text-xs font-medium ring-1 ring-inset ${toneBadge.accent}`}>
                        {t("defaultPrinter")}
                      </span>
                    )}
                  </span>
                  <span className="mt-1 flex flex-wrap items-center gap-x-1.5 text-[13px] text-fg-muted">
                    <span className="inline-flex items-center gap-1.5 font-medium">
                      <span aria-hidden className={`size-2 rounded-full ${toneDot[tone]}`} />
                      <span className={toneText[tone]}>
                        {t(`state.${printer.status.state}`)}
                      </span>
                    </span>
                    {details.map((detail) => (
                      <span key={detail}>· {t(`detail.${detail}`)}</span>
                    ))}
                    {spooled > 0 && <span className="tabular-nums">· {t("spoolerJobs", { count: spooled })}</span>}
                    <span>· {printer.kind === "network" ? t("networkPrinter") : t("systemPrinter")}</span>
                  </span>
                </span>
                <span
                  aria-hidden
                  className={`inline-flex size-[22px] shrink-0 items-center justify-center rounded-full border-2 transition duration-150 ${
                    checked ? "border-accent bg-accent" : "border-line-strong"
                  }`}
                >
                  <span
                    className={`size-2 rounded-full bg-white transition duration-150 ${checked ? "scale-100" : "scale-0"}`}
                  />
                </span>
              </button>
            );
          })}
        </div>
      )}
    </section>
  );
}
