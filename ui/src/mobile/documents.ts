// Prepares files picked on the phone before they are sent to the agent.
// PDF and HTML pass through as they are. PNG and JPEG images pass through
// unchanged unless they exceed 24 MP; other image formats (HEIC, WebP, …)
// and oversized images are decoded and re-encoded as JPEG on a canvas.

import type { PrintContent } from "@oneosx/print-agent";

/** Images above this many pixels are downscaled before upload. */
export const MAX_IMAGE_PIXELS = 24_000_000;
const JPEG_QUALITY = 0.92;
const MAX_NAME_CHARS = 128;
const IMAGE_EXTENSIONS = new Set(["jpg", "jpeg", "png", "heic", "heif", "webp", "gif", "bmp", "avif", "tif", "tiff"]);

export type DocumentContent = Extract<PrintContent, { type: "pdf" | "image" | "html" }>;

export interface PreparedDocument {
  name: string;
  /** Payload size in bytes. */
  bytes: number;
  content: DocumentContent;
  /** Object URL for an image preview; the caller must revoke it. */
  previewUrl?: string;
}

export type PrepareResult =
  | { ok: true; document: PreparedDocument }
  | { ok: false; reason: "empty" | "unsupported" | "unreadable" | "image" };

interface LoadedImage {
  source: CanvasImageSource;
  width: number;
  height: number;
  release(): void;
}

function extensionOf(name: string): string {
  const dot = name.lastIndexOf(".");
  return dot < 0 ? "" : name.slice(dot + 1).toLowerCase();
}

function cleanName(name: string): string {
  // The agent refuses control characters and names over 128 characters.
  const cleaned = Array.from(name)
    .filter((char) => {
      const code = char.codePointAt(0) ?? 0;
      return code >= 0x20 && code !== 0x7f;
    })
    .join("")
    .trim();
  const chars = Array.from(cleaned);
  return chars.length > MAX_NAME_CHARS ? chars.slice(0, MAX_NAME_CHARS).join("") : cleaned || "document";
}

async function loadImage(file: Blob): Promise<LoadedImage> {
  if (typeof createImageBitmap === "function") {
    try {
      const bitmap = await createImageBitmap(file, { imageOrientation: "from-image" });
      return {
        source: bitmap,
        width: bitmap.width,
        height: bitmap.height,
        release: () => {
          bitmap.close();
        },
      };
    } catch {
      // Fall back to an <img>, which decodes formats createImageBitmap skips.
    }
  }
  const url = URL.createObjectURL(file);
  try {
    const image = new Image();
    image.decoding = "async";
    await new Promise<void>((resolve, reject) => {
      image.onload = () => {
        resolve();
      };
      image.onerror = () => {
        reject(new Error("image decode failed"));
      };
      image.src = url;
    });
    return {
      source: image,
      width: image.naturalWidth,
      height: image.naturalHeight,
      release: () => {
        URL.revokeObjectURL(url);
      },
    };
  } catch (error) {
    URL.revokeObjectURL(url);
    throw error;
  }
}

function fitPixels(width: number, height: number, maxPixels: number): { width: number; height: number } {
  const pixels = width * height;
  if (pixels <= maxPixels) return { width, height };
  const scale = Math.sqrt(maxPixels / pixels);
  return { width: Math.max(1, Math.floor(width * scale)), height: Math.max(1, Math.floor(height * scale)) };
}

async function encodeJpeg(
  source: CanvasImageSource,
  width: number,
  height: number,
): Promise<{ bytes: Uint8Array; blob: Blob }> {
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const context = canvas.getContext("2d");
  if (!context) throw new Error("canvas 2d context unavailable");
  // JPEG has no alpha; transparent pixels would otherwise turn black.
  context.fillStyle = "#ffffff";
  context.fillRect(0, 0, width, height);
  context.drawImage(source, 0, 0, width, height);
  const blob = await new Promise<Blob | null>((resolve) => {
    canvas.toBlob(resolve, "image/jpeg", JPEG_QUALITY);
  });
  if (!blob) throw new Error("JPEG encoding failed");
  return { bytes: new Uint8Array(await blob.arrayBuffer()), blob };
}

export async function prepareDocument(file: File): Promise<PrepareResult> {
  if (file.size === 0) return { ok: false, reason: "empty" };
  const name = cleanName(file.name);
  const ext = extensionOf(file.name);
  const type = file.type.toLowerCase();

  const isPdf = type === "application/pdf" || ext === "pdf";
  const isHtml = type === "text/html" || type === "application/xhtml+xml" || ext === "html" || ext === "htm";
  const isImage = type.startsWith("image/") || IMAGE_EXTENSIONS.has(ext);

  if (isPdf) {
    const bytes = new Uint8Array(await file.arrayBuffer());
    return {
      ok: true,
      document: { name, bytes: bytes.byteLength, content: { type: "pdf", data: bytes } },
    };
  }

  if (isHtml) {
    const html = await file.text();
    if (html.trim() === "") return { ok: false, reason: "empty" };
    return {
      ok: true,
      document: { name, bytes: new TextEncoder().encode(html).byteLength, content: { type: "html", html } },
    };
  }

  if (!isImage) return { ok: false, reason: "unsupported" };

  let loaded: LoadedImage;
  try {
    loaded = await loadImage(file);
  } catch {
    return { ok: false, reason: "image" };
  }

  try {
    if (loaded.width === 0 || loaded.height === 0) return { ok: false, reason: "image" };
    const isPng = type === "image/png" || (type === "" && ext === "png");
    const isJpeg = type === "image/jpeg" || (type === "" && (ext === "jpg" || ext === "jpeg"));
    const oversized = loaded.width * loaded.height > MAX_IMAGE_PIXELS;
    if (!oversized && (isPng || isJpeg)) {
      const bytes = new Uint8Array(await file.arrayBuffer());
      const previewUrl = URL.createObjectURL(file);
      return {
        ok: true,
        document: { name, bytes: bytes.byteLength, content: { type: "image", data: bytes }, previewUrl },
      };
    }

    const size = fitPixels(loaded.width, loaded.height, MAX_IMAGE_PIXELS);
    const { bytes, blob } = await encodeJpeg(loaded.source, size.width, size.height);
    const previewUrl = URL.createObjectURL(blob);
    return {
      ok: true,
      document: { name, bytes: bytes.byteLength, content: { type: "image", data: bytes }, previewUrl },
    };
  } catch {
    return { ok: false, reason: "image" };
  } finally {
    loaded.release();
  }
}
