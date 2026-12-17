// Per-printer calibration: content offset, stretch, upside-down printing and,
// for command-language printers, darkness and speed. Saved as part of the
// printer profile; the agent applies it to every job on that printer.

import { Crosshair, Ruler, RotateCcw } from "lucide-react";
import { useId, useState, type KeyboardEvent, type ReactNode, type SubmitEvent } from "react";

import type { Calibration, Printer, PrinterProfile } from "../api";
import { t } from "../i18n/desktop";
import { useAction } from "./hooks";
import { formatMm } from "./status";
import { useStore } from "./store";
import { useToast } from "./toast";
import { Badge, Button, Dialog, ErrorMessage, Field, INPUT_CLASS, Switch } from "./ui";

/** Same bounds as the agent's profile validation (`Calibration` in `model.rs`). */
const OFFSET_MM = [-20, 20] as const;
const SCALE_PERCENT = [90, 110] as const;
const DARKNESS = [0, 15] as const;
const SPEED = [1, 14] as const;

/** Whether `calibration` changes anything; the agent omits it then. */
export function isCalibrated(calibration: Calibration | undefined): boolean {
  return calibration !== undefined && toCalibration(fromCalibration(calibration), true) !== undefined;
}

interface Values {
  offsetX: string;
  offsetY: string;
  scaleX: string;
  scaleY: string;
  rotate: boolean;
  darkness: string;
  speed: string;
}

const DEFAULT_VALUES: Values = {
  offsetX: "0",
  offsetY: "0",
  scaleX: "100",
  scaleY: "100",
  rotate: false,
  darkness: "",
  speed: "",
};

function fromCalibration(calibration: Calibration | undefined): Values {
  return {
    offsetX: formatMm(calibration?.offsetXMm ?? 0),
    offsetY: formatMm(calibration?.offsetYMm ?? 0),
    scaleX: formatMm(calibration?.scaleXPercent ?? 100),
    scaleY: formatMm(calibration?.scaleYPercent ?? 100),
    rotate: calibration?.rotate180 ?? false,
    darkness: calibration?.darkness === undefined ? "" : String(calibration.darkness),
    speed: calibration?.speed === undefined ? "" : String(calibration.speed),
  };
}

/** Signed decimal (`-1.5`, `2`) within `min..=max`, rounded to 0.1 like the agent. */
function parseSigned(text: string, [min, max]: readonly [number, number]): number | null {
  const trimmed = text.trim().replace("−", "-");
  if (!/^[-+]?\d+(\.\d+)?$/.test(trimmed)) return null;
  const value = Math.round(Number(trimmed) * 10) / 10;
  return value >= min && value <= max ? value : null;
}

/** Blank (the printer's own setting) or an integer within `min..=max`. */
function parseOptionalInteger(text: string, [min, max]: readonly [number, number]): number | null | undefined {
  const trimmed = text.trim();
  if (trimmed === "") return undefined;
  if (!/^\d+$/.test(trimmed)) return null;
  const value = Number(trimmed);
  return value >= min && value <= max ? value : null;
}

/**
 * The calibration the values describe, only non-default fields; `undefined`
 * when nothing changes. Invalid values count as their default (callers
 * validate first). Darkness and speed need a command language.
 */
function toCalibration(values: Values, commands: boolean): Calibration | undefined {
  const calibration: Calibration = {};
  const offsetX = parseSigned(values.offsetX, OFFSET_MM) ?? 0;
  const offsetY = parseSigned(values.offsetY, OFFSET_MM) ?? 0;
  const scaleX = parseSigned(values.scaleX, SCALE_PERCENT) ?? 100;
  const scaleY = parseSigned(values.scaleY, SCALE_PERCENT) ?? 100;
  if (offsetX !== 0) calibration.offsetXMm = offsetX;
  if (offsetY !== 0) calibration.offsetYMm = offsetY;
  if (scaleX !== 100) calibration.scaleXPercent = scaleX;
  if (scaleY !== 100) calibration.scaleYPercent = scaleY;
  if (values.rotate) calibration.rotate180 = true;
  if (commands) {
    const darkness = parseOptionalInteger(values.darkness, DARKNESS);
    const speed = parseOptionalInteger(values.speed, SPEED);
    if (typeof darkness === "number") calibration.darkness = darkness;
    if (typeof speed === "number") calibration.speed = speed;
  }
  return Object.keys(calibration).length > 0 ? calibration : undefined;
}

interface Errors {
  offsetX?: string;
  offsetY?: string;
  scaleX?: string;
  scaleY?: string;
  darkness?: string;
  speed?: string;
}

function validate(values: Values, commands: boolean): Errors {
  const errors: Errors = {};
  if (parseSigned(values.offsetX, OFFSET_MM) === null) errors.offsetX = t("validationOffset");
  if (parseSigned(values.offsetY, OFFSET_MM) === null) errors.offsetY = t("validationOffset");
  if (parseSigned(values.scaleX, SCALE_PERCENT) === null) errors.scaleX = t("validationScale");
  if (parseSigned(values.scaleY, SCALE_PERCENT) === null) errors.scaleY = t("validationScale");
  if (commands && parseOptionalInteger(values.darkness, DARKNESS) === null) errors.darkness = t("validationDarkness");
  if (commands && parseOptionalInteger(values.speed, SPEED) === null) errors.speed = t("validationSpeed");
  return errors;
}

export function CalibrationDialog({
  printer,
  open,
  onClose,
}: {
  /** `null` closes the dialog. */
  printer: Printer | null;
  open: boolean;
  onClose: () => void;
}) {
  return (
    <Dialog
      open={open && printer !== null}
      onClose={onClose}
      icon={Crosshair}
      size="lg"
      title={t("calibrationTitle")}
      description={printer ? t("calibrationDescription", { name: printer.name }) : undefined}
    >
      {printer && <CalibrationForm printer={printer} onDone={onClose} />}
    </Dialog>
  );
}

function CalibrationForm({ printer, onDone }: { printer: Printer; onDone: () => void }) {
  const { actions } = useStore();
  const notify = useToast();
  const commands = printer.profile.language !== "none";
  const saved = printer.profile.calibration;
  const [values, setValues] = useState(() => fromCalibration(saved));
  const [submitted, setSubmitted] = useState(false);
  const rotateId = useId();
  const rotateHintId = useId();
  const pageHintId = useId();

  const set = (key: keyof Values) => (value: string) => {
    setValues((current) => ({ ...current, [key]: value }));
  };

  const errors = validate(values, commands);
  const valid = Object.keys(errors).length === 0;
  const shown: Errors = submitted ? errors : {};
  const next = toCalibration(values, commands);
  const dirty = JSON.stringify(next) !== JSON.stringify(toCalibration(fromCalibration(saved), commands));

  const save = useAction(async () => {
    // The full profile: the update replaces it.
    const profile: PrinterProfile = { ...printer.profile };
    if (next) profile.calibration = next;
    else delete profile.calibration;
    await actions.updatePrinter(printer.id, { profile });
  });
  const page = useAction(actions.printCalibrationPage);

  const onSubmit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    setSubmitted(true);
    if (!valid) return;
    void save.run().then((ok) => {
      if (!ok) return;
      notify(t("calibrationSaved"));
      onDone();
    });
  };

  return (
    <form noValidate onSubmit={onSubmit} className="flex flex-col gap-5">
      <section className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2.5 rounded-xl border border-line bg-well px-4 py-3">
        <div className="min-w-0 flex-1 basis-56">
          <p className="text-[13px] leading-5 text-fg">{t("calibrationSteps")}</p>
          {dirty && (
            <p id={pageHintId} className="mt-0.5 text-xs leading-4 text-fg-subtle">
              {t("calibrationPageUsesSaved")}
            </p>
          )}
        </div>
        <Button
          size="sm"
          icon={Ruler}
          busy={page.busy}
          aria-describedby={dirty ? pageHintId : undefined}
          onClick={() => {
            void page.run(printer.id).then((ok) => {
              if (ok) notify(t("calibrationPageQueued", { printer: printer.name }));
            });
          }}
        >
          {t("calibrationPrintPage")}
        </Button>
        {page.error && <ErrorMessage error={page.error} detail className="basis-full" />}
      </section>

      <div className="grid gap-5 md:grid-cols-[minmax(0,1fr)_14rem]">
        <div className="flex flex-col gap-5">
          <FieldGroup title={t("calibrationPosition")}>
            <div className="grid grid-cols-2 gap-3">
              <Field label={t("calibrationOffsetX")} hint={t("calibrationOffsetXHint")} error={shown.offsetX ?? null}>
                {(control) => (
                  <NumberInput
                    control={control}
                    value={values.offsetX}
                    onChange={set("offsetX")}
                    step={0.1}
                    range={OFFSET_MM}
                    fallback={0}
                  />
                )}
              </Field>
              <Field label={t("calibrationOffsetY")} hint={t("calibrationOffsetYHint")} error={shown.offsetY ?? null}>
                {(control) => (
                  <NumberInput
                    control={control}
                    value={values.offsetY}
                    onChange={set("offsetY")}
                    step={0.1}
                    range={OFFSET_MM}
                    fallback={0}
                  />
                )}
              </Field>
            </div>
          </FieldGroup>

          <FieldGroup title={t("calibrationScale")} hint={t("calibrationScaleHint")}>
            <div className="grid grid-cols-2 gap-3">
              <Field label={t("calibrationScaleX")} error={shown.scaleX ?? null}>
                {(control) => (
                  <NumberInput
                    control={control}
                    value={values.scaleX}
                    onChange={set("scaleX")}
                    step={0.1}
                    range={SCALE_PERCENT}
                    fallback={100}
                  />
                )}
              </Field>
              <Field label={t("calibrationScaleY")} error={shown.scaleY ?? null}>
                {(control) => (
                  <NumberInput
                    control={control}
                    value={values.scaleY}
                    onChange={set("scaleY")}
                    step={0.1}
                    range={SCALE_PERCENT}
                    fallback={100}
                  />
                )}
              </Field>
            </div>
          </FieldGroup>

          <div className="flex items-start justify-between gap-4">
            <div className="min-w-0">
              <span id={rotateId} className="text-[13px] font-medium text-fg">
                {t("calibrationRotate")}
              </span>
              <p id={rotateHintId} className="mt-0.5 text-xs leading-4 text-fg-subtle">
                {t("calibrationRotateHint")}
              </p>
            </div>
            <Switch
              checked={values.rotate}
              labelledBy={rotateId}
              describedBy={rotateHintId}
              onChange={(rotate) => {
                setValues((current) => ({ ...current, rotate }));
              }}
            />
          </div>

          {commands && (
            <FieldGroup title={t("calibrationQuality")} hint={t("calibrationQualityHint")}>
              <div className="grid grid-cols-2 gap-3">
                <Field label={t("calibrationDarkness")} error={shown.darkness ?? null}>
                  {(control) => (
                    <NumberInput
                      control={control}
                      value={values.darkness}
                      onChange={set("darkness")}
                      step={1}
                      range={DARKNESS}
                      fallback={8}
                      placeholder={t("calibrationPrinterDefault")}
                    />
                  )}
                </Field>
                <Field label={t("calibrationSpeed")} error={shown.speed ?? null}>
                  {(control) => (
                    <NumberInput
                      control={control}
                      value={values.speed}
                      onChange={set("speed")}
                      step={1}
                      range={SPEED}
                      fallback={4}
                      placeholder={t("calibrationPrinterDefault")}
                    />
                  )}
                </Field>
              </div>
            </FieldGroup>
          )}
        </div>

        <Effect calibration={next} />
      </div>

      <ErrorMessage error={save.error} detail />

      {/* The scroll area has 1.5rem bottom padding; -bottom-6 pins the bar to its edge. */}
      <div className="sticky -bottom-6 -mx-6 -mb-6 flex items-center gap-2 border-t border-line bg-well px-6 py-3.5">
        <Button
          variant="ghost"
          icon={RotateCcw}
          disabled={save.busy || next === undefined}
          onClick={() => {
            setValues(DEFAULT_VALUES);
          }}
        >
          {t("calibrationReset")}
        </Button>
        <span className="flex-1" />
        <Button onClick={onDone} disabled={save.busy}>
          {t("cancel")}
        </Button>
        <Button type="submit" variant="primary" busy={save.busy}>
          {t("save")}
        </Button>
      </div>
    </form>
  );
}

function FieldGroup({ title, hint, children }: { title: string; hint?: string; children: ReactNode }) {
  const id = useId();
  return (
    <div role="group" aria-labelledby={id} className="flex flex-col gap-2.5">
      <div>
        <h3 id={id} className="text-[13px] font-semibold text-fg">
          {title}
        </h3>
        {hint && <p className="mt-0.5 text-xs leading-4 text-fg-subtle">{hint}</p>}
      </div>
      {children}
    </div>
  );
}

/** Text field for a number; ArrowUp/ArrowDown step it (Shift: ×10) within `range`. */
function NumberInput({
  control,
  value,
  onChange,
  step,
  range: [min, max],
  fallback,
  placeholder,
}: {
  control: { id: string; "aria-describedby"?: string; "aria-invalid"?: true };
  value: string;
  onChange: (value: string) => void;
  step: number;
  range: readonly [number, number];
  /** Where stepping starts from a blank or invalid field. */
  fallback: number;
  placeholder?: string;
}) {
  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    const direction = event.key === "ArrowUp" ? 1 : event.key === "ArrowDown" ? -1 : 0;
    if (direction === 0) return;
    event.preventDefault();
    const current = parseSigned(value, [min, max]) ?? fallback;
    const stepped = current + direction * step * (event.shiftKey ? 10 : 1);
    onChange(formatMm(Math.min(max, Math.max(min, stepped))));
  };

  return (
    <input
      {...control}
      className={`${INPUT_CLASS} font-mono tabular-nums`}
      value={value}
      inputMode={min < 0 ? "text" : "decimal"}
      autoComplete="off"
      spellCheck={false}
      placeholder={placeholder}
      onKeyDown={onKeyDown}
      onChange={(e) => {
        onChange(e.target.value);
      }}
    />
  );
}

/** Diagram scale: pixels per millimeter, so ±20 mm stays inside the sheet. */
const PX_PER_MM = 1.4;
const SHEET = { width: 200, height: 136 };
const CONTENT = { x: 52, y: 36, width: 96, height: 64 };

/** Live explanation: where the content lands on the sheet, plus the change in words. */
function Effect({ calibration }: { calibration: Calibration | undefined }) {
  const offsetX = calibration?.offsetXMm ?? 0;
  const offsetY = calibration?.offsetYMm ?? 0;
  const scaleX = (calibration?.scaleXPercent ?? 100) / 100;
  const scaleY = (calibration?.scaleYPercent ?? 100) / 100;
  const rotate = calibration?.rotate180 === true;
  const width = CONTENT.width * scaleX;
  const height = CONTENT.height * scaleY;
  const x = CONTENT.x + offsetX * PX_PER_MM;
  const y = CONTENT.y + offsetY * PX_PER_MM;

  const changes: string[] = [];
  if (offsetX > 0) changes.push(t("calibrationMoveRight", { mm: formatMm(offsetX) }));
  if (offsetX < 0) changes.push(t("calibrationMoveLeft", { mm: formatMm(-offsetX) }));
  if (offsetY > 0) changes.push(t("calibrationMoveDown", { mm: formatMm(offsetY) }));
  if (offsetY < 0) changes.push(t("calibrationMoveUp", { mm: formatMm(-offsetY) }));
  if (scaleX !== 1 || scaleY !== 1) {
    changes.push(t("calibrationScaled", { x: formatMm(scaleX * 100), y: formatMm(scaleY * 100) }));
  }
  if (rotate) changes.push(t("calibrationRotated"));

  return (
    <div className="flex flex-col gap-2.5 self-start rounded-xl border border-line bg-well p-3 md:sticky md:top-0">
      <h3 className="text-[13px] font-semibold text-fg">{t("calibrationEffect")}</h3>
      <svg
        role="img"
        aria-label={t("calibrationPreviewAlt")}
        viewBox={`0 0 ${String(SHEET.width)} ${String(SHEET.height)}`}
        className="w-full overflow-hidden rounded-md"
      >
        <rect width={SHEET.width} height={SHEET.height} className="fill-surface" />
        <rect
          x={0.5}
          y={0.5}
          width={SHEET.width - 1}
          height={SHEET.height - 1}
          rx={6}
          fill="none"
          className="stroke-line-strong"
        />
        {/* Where the content is designed to be. */}
        <rect
          x={CONTENT.x}
          y={CONTENT.y}
          width={CONTENT.width}
          height={CONTENT.height}
          rx={3}
          fill="none"
          strokeDasharray="4 3"
          className="stroke-fg-subtle/60"
        />
        {/* Where it prints. */}
        <g
          className="transition-transform duration-200 ease-out"
          style={{ transform: `translate(${String(x)}px, ${String(y)}px)` }}
        >
          <g
            className="transition-transform duration-200 ease-out"
            style={{
              transformBox: "fill-box",
              transformOrigin: "center",
              transform: rotate ? "rotate(180deg)" : "none",
            }}
          >
            <rect width={width} height={height} rx={3} className="fill-accent-soft stroke-accent" strokeWidth={1.5} />
            <rect x={10} y={12} width={width * 0.5} height={6} rx={2} className="fill-accent" />
            <rect x={10} y={24} width={width * 0.7} height={4} rx={2} className="fill-accent/45" />
            <rect x={10} y={32} width={width * 0.6} height={4} rx={2} className="fill-accent/45" />
            <g className="fill-accent">
              {[0, 3, 5, 9, 11, 14, 17, 19, 23, 26, 28, 31].map((bar) => (
                <rect key={bar} x={10 + bar * 2} y={height - 18} width={bar % 3 === 0 ? 3 : 1.5} height={10} />
              ))}
            </g>
          </g>
        </g>
      </svg>
      <div aria-live="polite" className="flex min-h-5.5 flex-wrap gap-1.5">
        {changes.length === 0 ? (
          <span className="text-xs leading-5.5 text-fg-muted">{t("calibrationNoChange")}</span>
        ) : (
          changes.map((change) => (
            <Badge key={change} tone="accent">
              {change}
            </Badge>
          ))
        )}
      </div>
    </div>
  );
}
