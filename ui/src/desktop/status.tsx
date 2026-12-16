// Status badges and labels for agent enums.

import type { JobState, PrinterProfile, PrinterState, ServiceStatus, Source, SpoolerJobStatus } from "../api";
import { t } from "../i18n/desktop";
import { Badge, type Tone } from "./ui";

const PRINTER_TONES: Record<PrinterState, Tone> = {
  ready: "success",
  busy: "info",
  paused: "warning",
  offline: "neutral",
  error: "danger",
  unknown: "neutral",
};

const JOB_TONES: Record<JobState, Tone> = {
  queued: "neutral",
  sending: "info",
  submitted: "success",
  printed: "success",
  failed: "danger",
  canceled: "neutral",
  expired: "warning",
};

export function PrinterStateBadge({ state }: { state: PrinterState }) {
  return (
    <Badge tone={PRINTER_TONES[state]} dot>
      {t(`printerState.${state}`)}
    </Badge>
  );
}

export function JobStateBadge({ state }: { state: JobState }) {
  return (
    <Badge tone={JOB_TONES[state]} dot>
      {t(`jobState.${state}`)}
    </Badge>
  );
}

export function spoolerStatusLabel(status: SpoolerJobStatus): string {
  return t(`spooler.${status}`);
}

export function serviceTone(service: ServiceStatus | null): Tone {
  if (!service) return "neutral";
  return service.state === "running" ? "success" : "danger";
}

export function serviceLabel(service: ServiceStatus | null): string {
  if (!service) return t("serviceStarting");
  return service.state === "running" ? t("serviceRunning") : t("serviceFailed");
}

export function sourceLabel(source: Source): string {
  switch (source.kind) {
    case "origin":
      return source.origin;
    case "device":
      return source.deviceName;
    case "local":
      return t("sourceLocal");
  }
}

/** `TSPL · 203 dpi · gbk` */
export function profileSummary(profile: PrinterProfile): string {
  return [t(`language.${profile.language}`), t("dpiValue", { dpi: profile.dpi }), profile.encoding].join(" · ");
}
