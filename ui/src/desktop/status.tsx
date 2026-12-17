// Status badges and labels for agent enums.

import type {
  BluetoothStatus,
  JobState,
  Media,
  NetworkProtocol,
  Printer,
  PrinterProfile,
  PrinterState,
  RawPortState,
  RelayStatus,
  ServiceStatus,
  Source,
  SpoolerJobStatus,
} from "../api";
import { t } from "../i18n/desktop";
import { errorText } from "../i18n/errors";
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
    case "shared":
      return t("sourceShared", { client: source.client });
    case "rawPort":
      return t("sourceRawPort", { port: source.port, client: source.client });
  }
}

export function relayTone(status: RelayStatus): Tone {
  switch (status.state) {
    case "connected":
      return "success";
    case "connecting":
      return "info";
    case "failed":
      return "danger";
    case "off":
      return "neutral";
  }
}

/** `已连接`, `连接中…`, `连接失败：原因`. */
export function relayText(status: RelayStatus): string {
  switch (status.state) {
    case "off":
      return t("relayOff");
    case "connecting":
      return t("relayConnecting");
    case "connected":
      return t("relayConnected");
    case "failed":
      return t("relayFailed", { reason: errorText(status.error.code, status.error.message) });
  }
}

const RAW_PORT_TONES: Record<RawPortState["state"], Tone> = {
  listening: "success",
  inactive: "neutral",
  failed: "danger",
};

export function RawPortStateBadge({ status }: { status: RawPortState }) {
  return (
    <span title={status.state === "failed" ? errorText(status.error.code, status.error.message) : undefined}>
      <Badge tone={RAW_PORT_TONES[status.state]} dot>
        {t(`rawPortState.${status.state}`)}
      </Badge>
    </span>
  );
}

/** `TSPL · 203 dpi · gbk` */
export function profileSummary(profile: PrinterProfile): string {
  return [t(`language.${profile.language}`), t("dpiValue", { dpi: profile.dpi }), profile.encoding].join(" · ");
}

/** Network printers configured before protocols existed speak RAW. */
export function printerProtocol(printer: Printer): NetworkProtocol | null {
  return printer.kind === "network" ? (printer.protocol ?? "raw") : null;
}

/** Millimeters without float noise: `2.5`, `100`. */
export function formatMm(value: number): string {
  return String(Math.round(value * 10) / 10);
}

/** `100×150 mm · 间隙 3 mm`, `80 mm 连续纸` */
export function mediaSummary(media: Media): string {
  const width = formatMm(media.widthMm);
  if (media.heightMm === undefined) return t("mediaRollValue", { width });
  const size = t("mediaSizeValue", { width, height: formatMm(media.heightMm) });
  return media.gapMm > 0 ? `${size} · ${t("mediaGapValue", { gap: formatMm(media.gapMm) })}` : size;
}

export function bluetoothTone(status: BluetoothStatus | null): Tone {
  switch (status?.state) {
    case "advertising":
      return "success";
    case "starting":
      return "info";
    case "unavailable":
      return "warning";
    case "off":
    case undefined:
      return "neutral";
  }
}

/** One line: `oneosx-ab12 · 已连接 1 台`, or the translated reason it is unavailable. */
export function bluetoothText(status: BluetoothStatus): string {
  switch (status.state) {
    case "off":
      return t("bluetoothOff");
    case "starting":
      return t("bluetoothStarting");
    case "advertising":
      return t("bluetoothAdvertising", { name: status.name, count: status.clients });
    case "unavailable":
      return errorText(status.error.code, status.error.message);
  }
}
