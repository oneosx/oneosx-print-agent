// Locale-aware formatting of agent timestamps and durations.

import { lang } from "../i18n";

const timeFormat = new Intl.DateTimeFormat(lang, {
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hourCycle: "h23",
});
const shortDateTimeFormat = new Intl.DateTimeFormat(lang, {
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});
const dateTimeFormat = new Intl.DateTimeFormat(lang, {
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});
const preciseTimeFormat = new Intl.DateTimeFormat(lang, {
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  fractionalSecondDigits: 3,
  hourCycle: "h23",
});

function parse(iso: string): Date | null {
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? null : date;
}

export function isSameDay(a: Date, b: Date): boolean {
  return a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();
}

/** Time of day for today's timestamps, short date and time otherwise. */
export function formatTimestamp(iso: string, now: Date): string {
  const date = parse(iso);
  if (!date) return iso;
  return isSameDay(date, now) ? timeFormat.format(date) : shortDateTimeFormat.format(date);
}

export function formatDateTime(iso: string): string {
  const date = parse(iso);
  return date ? dateTimeFormat.format(date) : iso;
}

/** `HH:mm:ss.SSS` for log lines. */
export function formatLogTime(iso: string): string {
  const date = parse(iso);
  return date ? preciseTimeFormat.format(date) : iso;
}

export function isToday(iso: string, now: Date): boolean {
  const date = parse(iso);
  return date !== null && isSameDay(date, now);
}

const byteFormats = (["byte", "kilobyte", "megabyte"] as const).map(
  (unit) => new Intl.NumberFormat(lang, { style: "unit", unit, unitDisplay: "short", maximumFractionDigits: 1 }),
);

/** `512 B`, `12.5 kB`, `3.2 MB` (1 kB = 1024 bytes, like file managers on Windows). */
export function formatBytes(bytes: number): string {
  let value = bytes;
  let index = 0;
  while (value >= 1024 && index < byteFormats.length - 1) {
    value /= 1024;
    index += 1;
  }
  return byteFormats[index]?.format(value) ?? String(bytes);
}

/** `m:ss` countdown; never negative. */
export function formatCountdown(ms: number): string {
  const total = Math.max(0, Math.ceil(ms / 1000));
  const minutes = Math.floor(total / 60);
  const seconds = total % 60;
  return `${String(minutes)}:${String(seconds).padStart(2, "0")}`;
}
