import {
  PrintAgentError,
  type Agent,
  type BarcodeKind,
  type Capabilities,
  type ColorMode,
  type Duplex,
  type Halftone,
  type JobRecord,
  type LabelTemplate,
  type Orientation,
  type PrintContent,
  type PrintOptions,
  type PrintRequest,
  type Printer,
  type Scale,
} from "@oneosx/print-agent";
import {
  Camera,
  Check,
  ChevronDown,
  FileText,
  FileUp,
  LoaderCircle,
  Minus,
  Plus,
  Printer as PrinterIcon,
  X,
} from "lucide-react";
import { useEffect, useId, useRef, useState, type ChangeEvent, type ReactNode } from "react";

import { t, type MobileMessageKey } from "../i18n/mobile";
import { prepareDocument, type PreparedDocument } from "./documents";
import { errorMessage, newIdempotencyKey } from "./session";
import { buttonSecondary, card, fieldLabel, input, pressable, segment, segmentTrack, tile } from "./styles";
import { Banner } from "./ui";

// Limits mirror `model::LabelTemplate` and the job rules in the agent.
const WIDTH = { min: 10, max: 200 };
const HEIGHT = { min: 10, max: 400 };
const GAP = { min: 0, max: 20 };
const COPIES = { min: 1, max: 100 };
const MAX_LINES = 50;
/** How long the Print button shows its success state. */
const SUCCESS_MS = 1600;

const PRESETS = [
  { id: "100x150", width: 100, height: 150 },
  { id: "76x130", width: 76, height: 130 },
  { id: "60x40", width: 60, height: 40 },
] as const;
type PresetId = (typeof PRESETS)[number]["id"] | "custom";
const PRESET_IDS: readonly string[] = [...PRESETS.map((preset) => preset.id), "custom"];

const BARCODES: readonly [BarcodeKind | "none", MobileMessageKey][] = [
  ["none", "barcodeNone"],
  ["code128", "barcodeCode128"],
  ["qrcode", "barcodeQr"],
];

const ENCODINGS = ["gbk", "utf-8", "big5", "shift_jis"] as const;

const LABEL_SIZE_KEY = "oneosx.printAgent.labelSize";
const PAPER_KEY = "oneosx.printAgent.paper";
const SCALE_KEY = "oneosx.printAgent.scale";
const PAPER_SIZE = { min: 1, max: 2000 };

function readPreference(key: string): string {
  try {
    return localStorage.getItem(key) ?? "";
  } catch {
    return "";
  }
}

function savePreference(key: string, value: string): void {
  try {
    if (value === "") localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {
    // Storage unavailable: remembered for this visit only.
  }
}

function readScalePreference(): Scale | "" {
  const stored = readPreference(SCALE_KEY);
  return stored === "actual" || stored === "fit" || stored === "fill" ? stored : "";
}

interface LabelSize {
  preset: PresetId;
  width: string;
  height: string;
  gap: string;
}

const DEFAULT_SIZE: LabelSize = { preset: "100x150", width: "100", height: "150", gap: "3" };

function readLabelSize(): LabelSize {
  try {
    const stored = localStorage.getItem(LABEL_SIZE_KEY);
    if (stored === null) return DEFAULT_SIZE;
    const value = JSON.parse(stored) as Partial<LabelSize>;
    return {
      preset: PRESET_IDS.includes(value.preset ?? "") ? (value.preset as PresetId) : DEFAULT_SIZE.preset,
      width: typeof value.width === "string" ? value.width : DEFAULT_SIZE.width,
      height: typeof value.height === "string" ? value.height : DEFAULT_SIZE.height,
      gap: typeof value.gap === "string" ? value.gap : DEFAULT_SIZE.gap,
    };
  } catch {
    return DEFAULT_SIZE;
  }
}

function saveLabelSize(size: LabelSize): void {
  try {
    localStorage.setItem(LABEL_SIZE_KEY, JSON.stringify(size));
  } catch {
    // Storage unavailable: remembered for this visit only.
  }
}

/** Parses a decimal typed on a phone keyboard (comma or dot); null when outside `range`. */
function parseNumber(text: string, range: { min: number; max: number }): number | null {
  const trimmed = text.trim().replace(",", ".");
  if (!/^\d+(\.\d+)?$/.test(trimmed)) return null;
  const value = Number(trimmed);
  return value >= range.min && value <= range.max ? value : null;
}

type Built = { content: PrintContent; documentName: string; options?: PrintOptions } | { error: string };

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${String(bytes)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function contentByteLength(data: Uint8Array | ArrayBuffer | Blob | string): number {
  if (typeof data === "string") return data.length;
  if (data instanceof Blob) return data.size;
  return data.byteLength;
}

interface PrintFormProps {
  agent: Agent;
  printer: Printer | undefined;
  onQueued: (record: JobRecord) => void;
  /** Returns true when the error was handled globally (e.g. the token was revoked). */
  onError: (error: unknown) => boolean;
}

export function PrintForm({ agent, printer, onQueued, onError }: PrintFormProps) {
  const id = useId();
  const [tab, setTab] = useState<"label" | "raw" | "file">("label");
  const [size, setSize] = useState<LabelSize>(readLabelSize);
  const [title, setTitle] = useState("");
  const [barcodeKind, setBarcodeKind] = useState<BarcodeKind | "none">("none");
  const [barcodeValue, setBarcodeValue] = useState("");
  const [lines, setLines] = useState("");
  const [raw, setRaw] = useState("");
  /** Empty: the printer profile's encoding. */
  const [encoding, setEncoding] = useState("");
  const [copies, setCopies] = useState("1");
  const [phase, setPhase] = useState<"idle" | "busy" | "done">("idle");
  const [problem, setProblem] = useState<string | null>(null);

  // File tab
  const printerId = printer?.id;
  const [capabilities, setCapabilities] = useState<Capabilities | null>(null);
  const [capabilitiesFor, setCapabilitiesFor] = useState<string | null>(null);
  const [capabilitiesError, setCapabilitiesError] = useState<string | null>(null);
  const [picked, setPicked] = useState<{ id: number; document: PreparedDocument } | null>(null);
  const [readingFile, setReadingFile] = useState(false);
  const [paper, setPaper] = useState(() => readPreference(PAPER_KEY));
  const [customWidth, setCustomWidth] = useState("");
  const [customHeight, setCustomHeight] = useState("");
  const [orientation, setOrientation] = useState<Orientation | "">("");
  const [duplex, setDuplex] = useState<Duplex | "">("");
  const [color, setColor] = useState<ColorMode | "">("");
  const [scaleChoice, setScaleChoice] = useState<Scale | "">(readScalePreference);
  const [halftone, setHalftone] = useState<Halftone>("threshold");
  const [pageRanges, setPageRanges] = useState("");
  const [tray, setTray] = useState("");
  const fileInput = useRef<HTMLInputElement>(null);
  const cameraInput = useRef<HTMLInputElement>(null);
  const previewUrl = useRef<string | null>(null);
  const readToken = useRef(0);
  const pickedSeq = useRef(0);

  const inFlight = useRef(false);
  /**
   * Key of a submission whose outcome is unknown (network error). Tapping print
   * again with the same payload reuses it, so the agent deduplicates instead
   * of printing twice.
   */
  const uncertain = useRef<{ key: string; payload: string } | null>(null);

  useEffect(() => {
    if (phase !== "done") return;
    const timer = setTimeout(() => {
      setPhase("idle");
    }, SUCCESS_MS);
    return () => {
      clearTimeout(timer);
    };
  }, [phase]);

  useEffect(() => {
    if (printerId === undefined) return;
    let active = true;
    agent.capabilities(printerId).then(
      (next) => {
        if (!active) return;
        setCapabilities(next);
        setCapabilitiesFor(printerId);
        setCapabilitiesError(null);
      },
      (error: unknown) => {
        if (!active) return;
        if (!onError(error)) {
          setCapabilities(null);
          setCapabilitiesFor(printerId);
          setCapabilitiesError(errorMessage(error));
        }
      },
    );
    return () => {
      active = false;
    };
  }, [agent, printerId, onError]);

  useEffect(
    () => () => {
      if (previewUrl.current !== null) URL.revokeObjectURL(previewUrl.current);
    },
    [],
  );

  const caps = capabilitiesFor === printerId ? capabilities : null;
  const capsError = capabilitiesFor === printerId ? capabilitiesError : null;
  const documentsSupported = caps?.documents === true;
  // The agent turns documents into 1-bit bitmaps only for RAW label and receipt printers.
  const rasterized = printer?.kind === "network" && printer.protocol === "raw";
  const fileUnsupported = caps !== null && !caps.documents;

  const replaceDocument = (next: PreparedDocument | null) => {
    if (previewUrl.current !== null) URL.revokeObjectURL(previewUrl.current);
    previewUrl.current = next?.previewUrl ?? null;
    if (next === null) {
      setPicked(null);
    } else {
      pickedSeq.current += 1;
      setPicked({ id: pickedSeq.current, document: next });
    }
  };

  const pickFile = async (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (!file) return;
    const token = ++readToken.current;
    setReadingFile(true);
    setProblem(null);
    try {
      const result = await prepareDocument(file);
      if (token !== readToken.current) {
        if (result.ok && result.document.previewUrl !== undefined) URL.revokeObjectURL(result.document.previewUrl);
        return;
      }
      if (!result.ok) {
        setProblem(
          t(
            result.reason === "empty"
              ? "invalid.fileEmpty"
              : result.reason === "unsupported"
                ? "invalid.fileUnsupported"
                : result.reason === "image"
                  ? "invalid.imageUnreadable"
                  : "invalid.fileUnreadable",
          ),
        );
        return;
      }
      replaceDocument(result.document);
    } catch {
      if (token === readToken.current) setProblem(t("invalid.fileUnreadable"));
    } finally {
      if (token === readToken.current) setReadingFile(false);
    }
  };

  const choosePaper = (value: string) => {
    setPaper(value);
    savePreference(PAPER_KEY, value);
  };

  const chooseScale = (value: Scale) => {
    setScaleChoice(value);
    savePreference(SCALE_KEY, value);
  };

  const updateSize = (patch: Partial<LabelSize>) => {
    const next = { ...size, ...patch };
    setSize(next);
    saveLabelSize(next);
  };

  const lineCount = lines.replace(/\s+$/, "") === "" ? 0 : lines.replace(/\s+$/, "").split("\n").length;

  const buildLabel = (): Built => {
    const preset = PRESETS.find((p) => p.id === size.preset);
    const width = preset ? preset.width : parseNumber(size.width, WIDTH);
    if (width === null) return { error: t("invalid.width", WIDTH) };
    const height = preset ? preset.height : parseNumber(size.height, HEIGHT);
    if (height === null) return { error: t("invalid.height", HEIGHT) };
    const gapMm = parseNumber(size.gap, GAP);
    if (gapMm === null) return { error: t("invalid.gap", GAP) };

    const label: LabelTemplate = { widthMm: width, heightMm: height, gapMm };
    const trimmedTitle = title.trim();
    if (trimmedTitle) label.title = trimmedTitle;
    if (barcodeKind !== "none") {
      const value = barcodeValue.trim();
      if (!value) return { error: t("invalid.barcode") };
      label.barcode = { kind: barcodeKind, value };
    }
    // Blank lines inside the body are intentional spacing; trailing ones are not.
    const body = lines.replace(/\s+$/, "");
    if (body) {
      const entries = body.split("\n");
      if (entries.length > MAX_LINES) return { error: t("invalid.lines", { max: MAX_LINES }) };
      label.lines = entries;
    }
    if (!label.title && !label.barcode && !label.lines) return { error: t("invalid.labelEmpty") };
    return {
      content: { type: "label", label },
      documentName: label.title ?? t("labelDocument", { width, height }),
    };
  };

  const buildRaw = (): Built => {
    if (!raw.trim()) return { error: t("invalid.rawEmpty") };
    // Sent exactly as typed: no newline or whitespace normalization.
    const content: PrintContent = encoding ? { type: "text", text: raw, encoding } : { type: "text", text: raw };
    return { content, documentName: t("rawDocument") };
  };

  const paperValue =
    paper === "custom"
      ? caps?.customPaper === true
        ? "custom"
        : ""
      : paper !== "" && caps?.papers.some((entry) => entry.id === paper) === true
        ? paper
        : caps?.defaultPaper !== undefined && caps.papers.some((entry) => entry.id === caps.defaultPaper)
          ? caps.defaultPaper
          : "";
  const trayValue = tray !== "" && caps?.trays.some((entry) => entry.id === tray) === true ? tray : "";
  const pickedType = picked?.document.content.type;
  const effectiveScale: Scale = scaleChoice !== "" ? scaleChoice : pickedType === "image" ? "fit" : "actual";

  const buildFile = (): Built => {
    if (readingFile) return { error: t("processingFile") };
    if (!picked) return { error: t("invalid.fileEmpty") };
    if (capsError !== null) return { error: capsError };
    if (caps === null) return { error: t("loadingOptions") };
    if (!caps.documents) return { error: t("fileUnsupportedPrinter") };

    const options: PrintOptions = {};
    if (paperValue === "custom") {
      const width = parseNumber(customWidth, PAPER_SIZE);
      if (width === null) return { error: t("invalid.paperSize", PAPER_SIZE) };
      const height = parseNumber(customHeight, PAPER_SIZE);
      if (height === null) return { error: t("invalid.paperSize", PAPER_SIZE) };
      options.paperSize = { widthMm: width, heightMm: height };
    } else if (paperValue !== "") {
      options.paper = paperValue;
    }
    if (orientation !== "") options.orientation = orientation;
    if (caps.duplex && duplex !== "") options.duplex = duplex;
    if (caps.color && color !== "") options.color = color;
    if (effectiveScale !== "actual") options.scale = effectiveScale;
    const ranges = picked.document.content.type === "pdf" ? pageRanges.trim() : "";
    if (ranges !== "") options.pages = ranges;
    if (trayValue !== "") options.tray = trayValue;
    if (rasterized && halftone !== "threshold") options.halftone = halftone;

    const built: Built = { content: picked.document.content, documentName: picked.document.name };
    if (Object.keys(options).length > 0) built.options = options;
    return built;
  };

  const submit = async () => {
    if (inFlight.current) return;
    if (!printer) {
      setProblem(t("selectPrinter"));
      return;
    }
    const copyCount = parseNumber(copies, COPIES);
    if (copyCount === null || !Number.isInteger(copyCount)) {
      setProblem(t("invalid.copies", COPIES));
      return;
    }
    const built = tab === "label" ? buildLabel() : tab === "raw" ? buildRaw() : buildFile();
    if ("error" in built) {
      setProblem(built.error);
      return;
    }

    const request: PrintRequest = {
      printer: printer.id,
      copies: copyCount,
      documentName: built.documentName,
      content: built.content,
    };
    if (built.options !== undefined) request.options = built.options;
    const payload =
      tab === "file" && picked !== null
        ? JSON.stringify({
            ...request,
            content:
              built.content.type === "pdf" || built.content.type === "image"
                ? {
                    type: built.content.type,
                    bytes: contentByteLength(built.content.data),
                    picked: picked.id,
                  }
                : built.content,
          })
        : JSON.stringify(request);
    const idempotencyKey = uncertain.current?.payload === payload ? uncertain.current.key : newIdempotencyKey();

    inFlight.current = true;
    setPhase("busy");
    setProblem(null);
    try {
      const job = await agent.print({ ...request, idempotencyKey });
      uncertain.current = null;
      onQueued(job.record);
      setPhase("done");
      if ("vibrate" in navigator) navigator.vibrate(12);
    } catch (error) {
      // The request may have reached the agent: keep the key for a retry.
      const maybeQueued = error instanceof PrintAgentError && error.code === "network_error";
      uncertain.current = maybeQueued ? { key: idempotencyKey, payload } : null;
      setPhase("idle");
      if (!onError(error)) setProblem(errorMessage(error));
    } finally {
      inFlight.current = false;
    }
  };

  const copyCount = Number(copies);
  const stepCopies = (delta: number) => {
    const base = Number.isInteger(copyCount) ? copyCount : 1;
    setCopies(String(Math.min(COPIES.max, Math.max(COPIES.min, base + delta))));
  };

  const fileTabDisabled = caps !== null && !caps.documents;
  const submitDisabled =
    !printer ||
    (tab === "file" && (fileUnsupported || capsError !== null || readingFile));

  return (
    <section className={card}>
      <div role="tablist" className={`${segmentTrack} m-3 mb-1 grid-cols-3`}>
        {(["label", "raw", "file"] as const).map((value) => {
          const disabled = value === "file" && fileTabDisabled;
          return (
            <button
              key={value}
              type="button"
              role="tab"
              aria-selected={tab === value}
              disabled={disabled}
              title={disabled ? t("fileUnsupportedPrinter") : undefined}
              className={`${segment(tab === value)} disabled:pointer-events-none disabled:opacity-40`}
              onClick={() => {
                setTab(value);
                setProblem(null);
              }}
            >
              {t(value === "label" ? "tabLabel" : value === "raw" ? "tabRaw" : "tabFile")}
            </button>
          );
        })}
      </div>
      {fileTabDisabled && tab !== "file" && (
        <p className="mx-4 mb-1 text-[13px] leading-snug text-fg-subtle">{t("fileUnsupportedPrinter")}</p>
      )}

      <form
        className="flex flex-col gap-5 px-4 pt-4 pb-5"
        noValidate
        onSubmit={(event) => {
          event.preventDefault();
          void submit();
        }}
      >
        {tab === "label" ? (
          <>
            <Field label={t("labelSize")}>
              <div className="grid grid-cols-2 gap-2">
                {PRESETS.map((preset) => (
                  <button
                    key={preset.id}
                    type="button"
                    aria-pressed={size.preset === preset.id}
                    className={`flex min-h-12 items-center gap-2.5 px-3 ${tile(size.preset === preset.id)}`}
                    onClick={() => {
                      updateSize({ preset: preset.id });
                    }}
                  >
                    <AspectGlyph width={preset.width} height={preset.height} active={size.preset === preset.id} />
                    <span className="text-[15px] font-medium text-fg tabular-nums">
                      {t("sizeValue", { width: preset.width, height: preset.height })}
                      <span className="ml-0.5 text-[13px] font-normal text-fg-subtle">{t("mm")}</span>
                    </span>
                  </button>
                ))}
                <button
                  type="button"
                  aria-pressed={size.preset === "custom"}
                  className={`flex min-h-12 items-center justify-center px-3 text-[15px] font-medium text-fg ${tile(size.preset === "custom")}`}
                  onClick={() => {
                    updateSize({ preset: "custom" });
                  }}
                >
                  {t("presetCustom")}
                </button>
              </div>
            </Field>

            <div className="grid grid-cols-3 gap-2.5">
              {size.preset === "custom" && (
                <>
                  <UnitField
                    id={`${id}-width`}
                    label={t("width")}
                    value={size.width}
                    onChange={(width) => {
                      updateSize({ width });
                    }}
                  />
                  <UnitField
                    id={`${id}-height`}
                    label={t("height")}
                    value={size.height}
                    onChange={(height) => {
                      updateSize({ height });
                    }}
                  />
                </>
              )}
              <UnitField
                id={`${id}-gap`}
                label={t("gap")}
                value={size.gap}
                onChange={(gap) => {
                  updateSize({ gap });
                }}
              />
            </div>

            <Field label={t("title")} htmlFor={`${id}-title`}>
              <input
                id={`${id}-title`}
                className={input}
                value={title}
                enterKeyHint="next"
                onChange={(event) => {
                  setTitle(event.target.value);
                }}
              />
            </Field>

            <Field label={t("barcode")}>
              <div role="radiogroup" aria-label={t("barcode")} className={`${segmentTrack} grid-cols-3`}>
                {BARCODES.map(([kind, key]) => (
                  <button
                    key={kind}
                    type="button"
                    role="radio"
                    aria-checked={barcodeKind === kind}
                    className={segment(barcodeKind === kind)}
                    onClick={() => {
                      setBarcodeKind(kind);
                    }}
                  >
                    {t(key)}
                  </button>
                ))}
              </div>
              {barcodeKind !== "none" && (
                <input
                  aria-label={t("barcodeValue")}
                  className={`${input} mt-2 font-mono text-[15px] motion-safe:animate-fade-in`}
                  value={barcodeValue}
                  placeholder={t("barcodeValue")}
                  autoCapitalize="off"
                  autoCorrect="off"
                  spellCheck={false}
                  onChange={(event) => {
                    setBarcodeValue(event.target.value);
                  }}
                />
              )}
            </Field>

            <Field
              label={t("lines")}
              htmlFor={`${id}-lines`}
              aside={
                <span className={`tabular-nums ${lineCount > MAX_LINES ? "text-danger" : ""}`}>
                  {t("linesCount", { count: lineCount, max: MAX_LINES })}
                </span>
              }
            >
              <textarea
                id={`${id}-lines`}
                className={`${input} min-h-28 resize-y py-3 leading-relaxed`}
                rows={4}
                value={lines}
                placeholder={t("linesHint")}
                onChange={(event) => {
                  setLines(event.target.value);
                }}
              />
            </Field>
          </>
        ) : tab === "raw" ? (
          <>
            <Field label={t("rawCommands")} htmlFor={`${id}-raw`}>
              <textarea
                id={`${id}-raw`}
                className={`${input} min-h-52 resize-y py-3 font-mono text-[13px] leading-relaxed`}
                rows={9}
                wrap="off"
                value={raw}
                placeholder={'SIZE 60 mm,40 mm\nGAP 3 mm,0\nCLS\nTEXT 40,40,"TSS24.BF2",0,1,1,"oneosx"\nPRINT 1,1'}
                autoCapitalize="off"
                autoCorrect="off"
                spellCheck={false}
                onChange={(event) => {
                  setRaw(event.target.value);
                }}
              />
            </Field>
            <Field label={t("encoding")} htmlFor={`${id}-encoding`}>
              <div className="relative">
                <select
                  id={`${id}-encoding`}
                  className={`${input} appearance-none pr-10`}
                  value={encoding}
                  onChange={(event) => {
                    setEncoding(event.target.value);
                  }}
                >
                  <option value="">{t("encodingDefault", { encoding: printer?.profile.encoding ?? "gbk" })}</option>
                  {ENCODINGS.map((name) => (
                    <option key={name} value={name}>
                      {name}
                    </option>
                  ))}
                </select>
                <ChevronDown
                  aria-hidden
                  className="pointer-events-none absolute top-1/2 right-3.5 size-[18px] -translate-y-1/2 text-fg-subtle"
                />
              </div>
            </Field>
          </>
        ) : (
          <>
            {fileUnsupported ? (
              <Banner tone="warning">{t("fileUnsupportedPrinter")}</Banner>
            ) : (
              <>
                <div>
                  <input
                    ref={fileInput}
                    type="file"
                    className="hidden"
                    accept="application/pdf,image/png,image/jpeg"
                    onChange={(event) => {
                      void pickFile(event);
                    }}
                  />
                  <input
                    ref={cameraInput}
                    type="file"
                    className="hidden"
                    accept="image/*"
                    capture="environment"
                    onChange={(event) => {
                      void pickFile(event);
                    }}
                  />
                  {picked ? (
                    <div className="flex items-center gap-3 rounded-xl border border-line-strong bg-surface p-3 dark:bg-sunken/60">
                      {picked.document.previewUrl !== undefined ? (
                        <img
                          src={picked.document.previewUrl}
                          alt=""
                          draggable={false}
                          className="size-11 shrink-0 rounded-lg border border-line object-cover"
                        />
                      ) : (
                        <span
                          aria-hidden
                          className="inline-flex size-11 shrink-0 items-center justify-center rounded-lg bg-sunken text-fg-muted"
                        >
                          <FileText className="size-5" />
                        </span>
                      )}
                      <div className="min-w-0 flex-1">
                        <p className="truncate text-[15px] font-medium text-fg">{picked.document.name}</p>
                        <p className="mt-0.5 text-[13px] text-fg-subtle tabular-nums">
                          {formatBytes(picked.document.bytes)}
                        </p>
                      </div>
                      <div className="flex shrink-0 items-center">
                        <button
                          type="button"
                          aria-label={t("changeFile")}
                          disabled={readingFile}
                          onClick={() => {
                            fileInput.current?.click();
                          }}
                          className="inline-flex size-11 items-center justify-center rounded-xl text-fg-muted active:bg-sunken disabled:opacity-40"
                        >
                          <FileUp aria-hidden className="size-[18px]" />
                        </button>
                        <button
                          type="button"
                          aria-label={t("removeFile")}
                          disabled={readingFile}
                          onClick={() => {
                            replaceDocument(null);
                            setProblem(null);
                          }}
                          className="inline-flex size-11 items-center justify-center rounded-xl text-fg-muted active:bg-sunken disabled:opacity-40"
                        >
                          <X aria-hidden className="size-5" />
                        </button>
                      </div>
                    </div>
                  ) : (
                    <div className="rounded-xl border border-dashed border-line-strong bg-sunken/40 p-3.5">
                      <div className="mb-3 flex items-center gap-3">
                        <span
                          aria-hidden
                          className="inline-flex size-10 shrink-0 items-center justify-center rounded-xl bg-surface text-fg-muted ring-1 ring-line dark:bg-sunken"
                        >
                          <FileText className="size-5" />
                        </span>
                        <span className="text-[15px] font-medium text-fg">{t("fileHint")}</span>
                      </div>
                      <div className="grid grid-cols-2 gap-2.5">
                        <button
                          type="button"
                          disabled={readingFile}
                          onClick={() => {
                            fileInput.current?.click();
                          }}
                          className={buttonSecondary}
                        >
                          <FileUp aria-hidden className="size-[18px]" />
                          {t("chooseFile")}
                        </button>
                        <button
                          type="button"
                          disabled={readingFile}
                          onClick={() => {
                            cameraInput.current?.click();
                          }}
                          className={buttonSecondary}
                        >
                          <Camera aria-hidden className="size-[18px]" />
                          {t("takePhoto")}
                        </button>
                      </div>
                    </div>
                  )}
                </div>
                {readingFile && (
                  <p role="status" className="flex items-center gap-2 text-sm text-fg-muted">
                    <LoaderCircle aria-hidden className="size-4 animate-spin" />
                    {t("processingFile")}
                  </p>
                )}
                {capsError !== null && <Banner tone="danger">{capsError}</Banner>}
                {caps === null && capsError === null && printer && (
                  <p role="status" className="flex items-center gap-2 text-sm text-fg-muted">
                    <LoaderCircle aria-hidden className="size-4 animate-spin" />
                    {t("loadingOptions")}
                  </p>
                )}
                {documentsSupported && (
                  <div className="flex flex-col gap-4">
                    <h3 className="text-[13px] font-semibold tracking-wide text-fg-subtle uppercase">
                      {t("documentOptions")}
                    </h3>
                    <div className="grid grid-cols-2 gap-x-2.5 gap-y-4">
                      {(caps.papers.length > 0 || caps.customPaper) && (
                        <div className="col-span-2">
                          <SelectField
                            id={`${id}-paper`}
                            label={t("paper")}
                            value={paperValue}
                            onChange={choosePaper}
                          >
                            <option value="">{t("paperDefault")}</option>
                            {caps.papers.map((entry) => (
                              <option key={entry.id} value={entry.id}>
                                {entry.name}
                              </option>
                            ))}
                            {caps.customPaper && <option value="custom">{t("paperCustom")}</option>}
                          </SelectField>
                        </div>
                      )}
                      {paperValue === "custom" && (
                        <>
                          <UnitField
                            id={`${id}-paper-width`}
                            label={t("width")}
                            value={customWidth}
                            onChange={setCustomWidth}
                          />
                          <UnitField
                            id={`${id}-paper-height`}
                            label={t("height")}
                            value={customHeight}
                            onChange={setCustomHeight}
                          />
                        </>
                      )}
                      <SelectField
                        id={`${id}-orientation`}
                        label={t("orientation")}
                        value={orientation}
                        onChange={(value) => {
                          setOrientation(value as Orientation | "");
                        }}
                      >
                        <option value="">{t("orientationAuto")}</option>
                        <option value="portrait">{t("orientationPortrait")}</option>
                        <option value="landscape">{t("orientationLandscape")}</option>
                      </SelectField>
                      <SelectField
                        id={`${id}-scale`}
                        label={t("scale")}
                        value={effectiveScale}
                        onChange={(value) => {
                          chooseScale(value as Scale);
                        }}
                      >
                        <option value="actual">{t("scaleActual")}</option>
                        <option value="fit">{t("scaleFit")}</option>
                        <option value="fill">{t("scaleFill")}</option>
                      </SelectField>
                      {caps.duplex && (
                        <SelectField
                          id={`${id}-duplex`}
                          label={t("duplex")}
                          value={duplex}
                          onChange={(value) => {
                            setDuplex(value as Duplex | "");
                          }}
                        >
                          <option value="">{t("optionDefault")}</option>
                          <option value="simplex">{t("duplexSimplex")}</option>
                          <option value="long_edge">{t("duplexLongEdge")}</option>
                          <option value="short_edge">{t("duplexShortEdge")}</option>
                        </SelectField>
                      )}
                      {caps.color && (
                        <SelectField
                          id={`${id}-color`}
                          label={t("color")}
                          value={color}
                          onChange={(value) => {
                            setColor(value as ColorMode | "");
                          }}
                        >
                          <option value="">{t("optionDefault")}</option>
                          <option value="color">{t("colorColor")}</option>
                          <option value="monochrome">{t("colorMonochrome")}</option>
                        </SelectField>
                      )}
                      {rasterized && (
                        <SelectField
                          id={`${id}-halftone`}
                          label={t("halftone")}
                          value={halftone}
                          onChange={(value) => {
                            setHalftone(value as Halftone);
                          }}
                        >
                          <option value="threshold">{t("halftoneThreshold")}</option>
                          <option value="dither">{t("halftoneDither")}</option>
                        </SelectField>
                      )}
                      {caps.trays.length > 0 && (
                        <SelectField
                          id={`${id}-tray`}
                          label={t("tray")}
                          value={trayValue}
                          onChange={setTray}
                        >
                          <option value="">{t("optionDefault")}</option>
                          {caps.trays.map((entry) => (
                            <option key={entry.id} value={entry.id}>
                              {entry.name}
                            </option>
                          ))}
                        </SelectField>
                      )}
                      {picked?.document.content.type === "pdf" && (
                        <Field label={t("pages")} htmlFor={`${id}-pages`}>
                          <input
                            id={`${id}-pages`}
                            className={`${input} tabular-nums`}
                            placeholder={t("pagesHint")}
                            value={pageRanges}
                            autoCapitalize="off"
                            autoCorrect="off"
                            spellCheck={false}
                            onChange={(event) => {
                              setPageRanges(event.target.value);
                            }}
                          />
                        </Field>
                      )}
                    </div>
                  </div>
                )}
              </>
            )}
          </>
        )}

        {/* Sticky action bar: copies and Print, always within thumb reach. */}
        <div className="fixed inset-x-0 bottom-0 z-20 border-t border-line bg-canvas/85 shadow-bar backdrop-blur-xl backdrop-saturate-150">
          <div className="mx-auto max-w-xl px-4 pt-3 pb-[max(0.75rem,env(safe-area-inset-bottom))]">
            {problem && (
              <div className="mb-2.5">
                <Banner
                  tone="danger"
                  onDismiss={() => {
                    setProblem(null);
                  }}
                >
                  {problem}
                </Banner>
              </div>
            )}
            <div className="flex items-center gap-2.5">
              <div
                role="group"
                aria-label={t("copies")}
                className="flex h-14 shrink-0 items-center rounded-xl border border-line-strong bg-surface shadow-card dark:bg-sunken"
              >
                <StepButton
                  label={t("decreaseCopies")}
                  disabled={copyCount <= COPIES.min}
                  onClick={() => {
                    stepCopies(-1);
                  }}
                >
                  <Minus aria-hidden className="size-[18px]" />
                </StepButton>
                <input
                  aria-label={t("copies")}
                  className="h-full w-10 bg-transparent text-center text-[17px] font-semibold text-fg tabular-nums focus:outline-none"
                  inputMode="numeric"
                  value={copies}
                  onChange={(event) => {
                    setCopies(event.target.value);
                  }}
                />
                <StepButton
                  label={t("increaseCopies")}
                  disabled={copyCount >= COPIES.max}
                  onClick={() => {
                    stepCopies(1);
                  }}
                >
                  <Plus aria-hidden className="size-[18px]" />
                </StepButton>
              </div>
              <button
                type="submit"
                aria-busy={phase === "busy"}
                disabled={submitDisabled}
                className={`inline-flex h-14 flex-1 items-center justify-center gap-2 rounded-xl text-[17px] font-semibold text-on-accent disabled:opacity-50 ${pressable} ${
                  phase === "done"
                    ? "bg-[#047857] shadow-[0_4px_14px_-4px_rgb(4_120_87/0.5)]"
                    : "bg-accent shadow-accent active:bg-accent-strong"
                }`}
              >
                {phase === "busy" ? (
                  <LoaderCircle aria-hidden className="size-5 animate-spin" />
                ) : phase === "done" ? (
                  <Check aria-hidden className="size-5 motion-safe:animate-pop" strokeWidth={2.5} />
                ) : (
                  <PrinterIcon aria-hidden className="size-5" />
                )}
                <span aria-live="polite">
                  {phase === "busy" ? t("printing") : phase === "done" ? t("printQueued") : t("print")}
                </span>
              </button>
            </div>
          </div>
        </div>
      </form>
    </section>
  );
}

function Field({
  label,
  htmlFor,
  aside,
  children,
}: {
  label: string;
  htmlFor?: string;
  aside?: ReactNode;
  children: ReactNode;
}) {
  const heading = htmlFor ? (
    <label htmlFor={htmlFor} className={fieldLabel}>
      {label}
    </label>
  ) : (
    <span className={fieldLabel}>{label}</span>
  );
  return (
    <div>
      {aside ? (
        <div className="flex items-baseline justify-between gap-3">
          {heading}
          <span className="text-[13px] text-fg-subtle">{aside}</span>
        </div>
      ) : (
        heading
      )}
      {children}
    </div>
  );
}

/** Labelled select with the shared input styling and chevron. */
function SelectField({
  id,
  label,
  value,
  onChange,
  children,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
  children: ReactNode;
}) {
  return (
    <Field label={label} htmlFor={id}>
      <div className="relative">
        <select
          id={id}
          className={`${input} appearance-none pr-10`}
          value={value}
          onChange={(event) => {
            onChange(event.target.value);
          }}
        >
          {children}
        </select>
        <ChevronDown
          aria-hidden
          className="pointer-events-none absolute top-1/2 right-3.5 size-[18px] -translate-y-1/2 text-fg-subtle"
        />
      </div>
    </Field>
  );
}

/** Numeric millimetre input with the unit inside the field. */
function UnitField({
  id,
  label,
  value,
  onChange,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
}) {
  return (
    <div>
      <label htmlFor={id} className={fieldLabel}>
        {label}
      </label>
      <div className="relative">
        <input
          id={id}
          className={`${input} pr-10 tabular-nums`}
          inputMode="decimal"
          value={value}
          onChange={(event) => {
            onChange(event.target.value);
          }}
        />
        <span aria-hidden className="pointer-events-none absolute top-1/2 right-3 -translate-y-1/2 text-sm text-fg-subtle">
          {t("mm")}
        </span>
      </div>
    </div>
  );
}

/** Tiny rectangle with the label's proportions. */
function AspectGlyph({ width, height, active }: { width: number; height: number; active: boolean }) {
  const box = 18;
  const scale = box / Math.max(width, height);
  return (
    <span aria-hidden className="inline-flex size-[18px] shrink-0 items-center justify-center">
      <span
        className={`rounded-[3px] border-[1.5px] transition-colors duration-150 ${active ? "border-accent-fg bg-accent/15" : "border-fg-subtle"}`}
        style={{ width: Math.round(width * scale), height: Math.round(height * scale) }}
      />
    </span>
  );
}

function StepButton({
  label,
  disabled,
  onClick,
  children,
}: {
  label: string;
  disabled: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      aria-label={label}
      disabled={disabled}
      onClick={onClick}
      className={`inline-flex h-full w-11 items-center justify-center rounded-xl text-fg-muted active:bg-sunken disabled:opacity-35 ${pressable}`}
    >
      {children}
    </button>
  );
}
