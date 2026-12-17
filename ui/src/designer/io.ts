// Template files: parsing what users open or paste, and what export and copy produce.

import type { PrintTemplate } from "../api";
import type { DesignerMessageKey } from "../i18n/designer";

/** Larger files are refused before reading (10 MB images as base64 fit well below). */
export const MAX_TEMPLATE_FILE_BYTES = 20 * 1024 * 1024;

const ELEMENT_TYPES: Record<string, true> = { text: true, barcode: true, line: true, rect: true, image: true, table: true };

export type ParsedTemplate =
  | { ok: true; template: PrintTemplate; data?: unknown }
  | { ok: false; error: DesignerMessageKey };

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** The template's outline; the agent validates every field when it previews or prints. */
function looksLikeTemplate(value: unknown): value is PrintTemplate {
  if (!isObject(value) || value.version !== 1 || !isObject(value.page) || !Array.isArray(value.elements)) {
    return false;
  }
  const { widthMm, heightMm } = value.page;
  if (typeof widthMm !== "number" || (heightMm !== null && typeof heightMm !== "number")) return false;
  return value.elements.every(
    (element) =>
      isObject(element) &&
      typeof element.id === "string" &&
      typeof element.type === "string" &&
      Object.hasOwn(ELEMENT_TYPES, element.type) &&
      typeof element.xMm === "number" &&
      typeof element.yMm === "number" &&
      typeof element.widthMm === "number" &&
      typeof element.heightMm === "number",
  );
}

/**
 * Accepts a template, or print content carrying one (`{ template, data }`,
 * as in `{ type: "template", … }` job content and design requests).
 */
export function parseTemplate(text: string): ParsedTemplate {
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return { ok: false, error: "invalidJson" };
  }
  if (looksLikeTemplate(value)) return { ok: true, template: value };
  if (isObject(value) && looksLikeTemplate(value.template)) {
    return value.data === undefined
      ? { ok: true, template: value.template }
      : { ok: true, template: value.template, data: value.data };
  }
  return { ok: false, error: "invalidTemplate" };
}

/** Images in templates: PNG or JPEG data URLs, at most 10 MB decoded (the agent's limit). */
export const MAX_IMAGE_BYTES = 10 * 1024 * 1024;

export type ReadImage = { ok: true; url: string } | { ok: false; error: DesignerMessageKey };

/** Reads a picked image as a data URL; PNG and JPEG only (by content, not by name). */
export async function readImage(file: File): Promise<ReadImage> {
  if (file.size > MAX_IMAGE_BYTES) return { ok: false, error: "imageTooLarge" };
  let bytes: Uint8Array;
  try {
    bytes = new Uint8Array(await file.arrayBuffer());
  } catch {
    return { ok: false, error: "imageReadFailed" };
  }
  const png = bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47;
  const jpeg = bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff;
  if (!png && !jpeg) return { ok: false, error: "imageType" };
  // Chunked: `fromCharCode` takes its arguments on the stack.
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return { ok: true, url: `data:image/${png ? "png" : "jpeg"};base64,${btoa(binary)}` };
}

export function templateJson(template: PrintTemplate): string {
  return `${JSON.stringify(template, null, 2)}\n`;
}

/** File name for export: the template name without characters file systems reject. */
export function templateFileName(template: PrintTemplate, fallback: string): string {
  const base = (template.name ?? "").replace(/[\\/:*?"<>|\p{Cc}]+/gu, " ").trim() || fallback;
  return `${base.slice(0, 80)}.json`;
}

/** A ready-to-paste JS SDK call printing this template with the sample data. */
export function sdkSnippet(template: PrintTemplate, data: unknown): string {
  const hasData = !(isObject(data) && Object.keys(data).length === 0) && data !== undefined;
  return [
    'import { connect } from "@oneosx/print-agent";',
    "",
    `const template = ${JSON.stringify(template, null, 2)};`,
    "",
    "const agent = await connect();",
    "const job = await agent.print({",
    hasData
      ? `  content: { type: "template", template, data: ${JSON.stringify(data, null, 2).replace(/\n/g, "\n  ")} },`
      : '  content: { type: "template", template },',
    "});",
    "await job.done();",
    "",
  ].join("\n");
}
