// Right panel: properties of the selection, or the page when nothing is selected.

import {
  AlignCenter,
  AlignJustify,
  AlignLeft,
  AlignRight,
  AlignVerticalJustifyCenter,
  AlignVerticalJustifyEnd,
  AlignVerticalJustifyStart,
  ArrowDown,
  ArrowUp,
  Bold,
  BringToFront,
  CopyPlus,
  ImageUp,
  Italic,
  PanelRightClose,
  Plus,
  SendToBack,
  Trash2,
  Underline,
  X,
} from "lucide-react";
import { useRef, useState, type ReactNode } from "react";

import type {
  BarcodeElement,
  BarcodeSymbology,
  FontFamily,
  ImageElement,
  LineElement,
  LineStyle,
  RectElement,
  Rotation,
  TableColumn,
  TableElement,
  TemplateElement,
  TextElement,
} from "../api";
import { Button, SegmentedControl, Select, type SelectOption } from "../desktop/ui";
import { t, type DesignerMessageKey } from "../i18n/designer";
import { ColorInput, COMPACT_SELECT, IconButton, NumberInput, Prop, PropGroup, SwitchRow, TextInput } from "./controls";
import { readImage } from "./io";
import { paletteItemOf, paletteLabel } from "./palette";
import {
  cloneElements,
  PAGE_PRESETS,
  selectedElements,
  useDesigner,
  withPatch,
  type ElementPatch,
  type PagePreset,
  type Removable,
} from "./state";

const MM = "mm";
const PT = "pt";

export function PropertiesPanel({ onCollapse }: { onCollapse?: () => void }) {
  const { state } = useDesigner();
  const selected = selectedElements(state);
  const [first] = selected;
  if (first === undefined) return <PageProperties onCollapse={onCollapse} />;
  // Keyed so local field drafts never leak from one element to the next.
  if (selected.length === 1) return <ElementProperties key={first.id} element={first} onCollapse={onCollapse} />;
  return <MultiProperties elements={selected} onCollapse={onCollapse} />;
}

function PanelTitle({
  title,
  detail,
  onCollapse,
}: {
  title: string;
  detail?: string | undefined;
  onCollapse?: (() => void) | undefined;
}) {
  return (
    <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line pr-2 pl-4">
      <h2 className="truncate text-[13px] font-semibold text-fg">{title}</h2>
      {detail && <span className="truncate font-mono text-xs text-fg-subtle">{detail}</span>}
      {onCollapse && (
        <IconButton icon={PanelRightClose} label={t("collapseRight")} onClick={onCollapse} className="ml-auto" />
      )}
    </div>
  );
}

// ---------------------------------------------------------------------------
// Page

export function presetLabel(preset: PagePreset): string {
  switch (preset.id) {
    case "a4":
      return t("presetA4");
    case "a5":
      return t("presetA5");
    case "receipt80":
      return t("presetReceipt80");
    case "receipt58":
      return t("presetReceipt58");
    default:
      return t("presetSize", { width: preset.widthMm, height: preset.heightMm ?? "∞" });
  }
}

/** Height used when continuous paper is switched off. */
const DEFAULT_HEIGHT_MM = 100;

function PageProperties({ onCollapse }: { onCollapse?: (() => void) | undefined }) {
  const { state, dispatch } = useDesigner();
  const { page, name } = state.template;
  const height = page.heightMm;
  const continuous = height === null;
  const preset = PAGE_PRESETS.find((p) => p.widthMm === page.widthMm && p.heightMm === page.heightMm);
  const presetOptions: SelectOption<string>[] = [
    ...PAGE_PRESETS.map((p) => ({ value: p.id, label: presetLabel(p) })),
    { value: "custom", label: t("presetCustom") },
  ];
  // The fixed height before continuous paper was switched on, restored when it is switched off.
  const [lastHeight, setLastHeight] = useState(DEFAULT_HEIGHT_MM);

  return (
    <>
      <PanelTitle title={t("pageSettings")} onCollapse={onCollapse} />
      <PropGroup title={t("name")}>
        <TextInput
          label={t("name")}
          value={name ?? ""}
          placeholder={t("untitled")}
          maxLength={100}
          onChange={(value) => {
            dispatch({ type: "setName", name: value });
          }}
        />
      </PropGroup>
      <PropGroup title={t("pageSize")}>
        <Prop label={t("preset")}>
          {(id) => (
            <Select
              id={id}
              className={COMPACT_SELECT}
              value={preset?.id ?? "custom"}
              options={presetOptions}
              onChange={(value) => {
                const next = PAGE_PRESETS.find((p) => p.id === value);
                if (next) dispatch({ type: "setPage", page: { widthMm: next.widthMm, heightMm: next.heightMm } });
              }}
            />
          )}
        </Prop>
        <div className="grid grid-cols-2 gap-2">
          <Prop label={t("width")}>
            {(id) => (
              <NumberInput
                id={id}
                value={page.widthMm}
                min={10}
                max={1000}
                unit={MM}
                onChange={(widthMm) => {
                  dispatch({ type: "setPage", page: { widthMm } });
                }}
              />
            )}
          </Prop>
          {height !== null && (
            <Prop label={t("height")}>
              {(id) => (
                <NumberInput
                  id={id}
                  value={height}
                  min={10}
                  max={2000}
                  unit={MM}
                  onChange={(heightMm) => {
                    dispatch({ type: "setPage", page: { heightMm } });
                  }}
                />
              )}
            </Prop>
          )}
        </div>
        <SwitchRow
          label={t("continuous")}
          hint={t("continuousHint")}
          checked={continuous}
          onChange={(on) => {
            if (on) setLastHeight(height ?? DEFAULT_HEIGHT_MM);
            dispatch({ type: "setPage", page: { heightMm: on ? null : lastHeight } });
          }}
        />
      </PropGroup>
      <BackgroundGroup />
    </>
  );
}

/** Picks a PNG/JPEG file and hands over its data URL; shows why a file was refused. */
function ImagePicker({
  label,
  onPick,
  variant = "secondary",
}: {
  label: string;
  onPick: (url: string) => void;
  variant?: "secondary" | "ghost";
}) {
  const input = useRef<HTMLInputElement>(null);
  const [error, setError] = useState<DesignerMessageKey | null>(null);
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <Button
        size="sm"
        variant={variant}
        icon={ImageUp}
        onClick={() => {
          input.current?.click();
        }}
      >
        {label}
      </Button>
      <input
        ref={input}
        type="file"
        accept="image/png,image/jpeg"
        className="hidden"
        tabIndex={-1}
        onChange={(event) => {
          const file = event.target.files?.[0];
          event.target.value = "";
          if (!file) return;
          void readImage(file).then((result) => {
            if (result.ok) {
              setError(null);
              onPick(result.url);
            } else {
              setError(result.error);
            }
          });
        }}
      />
      {error && (
        <p role="alert" className="text-xs leading-4 text-danger">
          {t(error)}
        </p>
      )}
    </div>
  );
}

function BackgroundGroup() {
  const { state, dispatch } = useDesigner();
  const { background } = state.template.page;
  const opacity = background?.opacity ?? 0.5;
  return (
    <PropGroup title={t("background")}>
      {background ? (
        <>
          <div className="flex items-start gap-3">
            <img
              src={background.image}
              alt=""
              className="h-16 w-24 shrink-0 rounded-md border border-line bg-white object-contain"
            />
            <div className="flex min-w-0 flex-col gap-1.5">
              <ImagePicker
                label={t("replace")}
                onPick={(image) => {
                  dispatch({ type: "setPage", page: { background: { ...background, image } } });
                }}
              />
              <Button
                size="sm"
                variant="dangerGhost"
                icon={X}
                onClick={() => {
                  dispatch({ type: "setPage", page: { background: undefined } });
                }}
              >
                {t("remove")}
              </Button>
            </div>
          </div>
          <Prop label={t("opacity")}>
            {(id) => (
              <div className="flex items-center gap-3">
                <input
                  id={id}
                  type="range"
                  min={0}
                  max={1}
                  step={0.05}
                  value={opacity}
                  onFocus={() => {
                    dispatch({ type: "beginGesture" });
                  }}
                  onBlur={() => {
                    dispatch({ type: "endGesture" });
                  }}
                  onChange={(event) => {
                    dispatch({
                      type: "setPage",
                      page: { background: { ...background, opacity: Number(event.target.value) } },
                    });
                  }}
                  className="h-1.5 min-w-0 flex-1 cursor-default accent-accent"
                />
                <span className="w-9 text-right text-xs text-fg-muted tabular-nums">
                  {Math.round(opacity * 100)}%
                </span>
              </div>
            )}
          </Prop>
          <SwitchRow
            label={t("printBackground")}
            hint={t("printBackgroundHint")}
            checked={background.print === true}
            onChange={(print) => {
              dispatch({ type: "setPage", page: { background: { ...background, print } } });
            }}
          />
        </>
      ) : (
        <>
          <p className="text-xs leading-4 text-fg-subtle">{t("backgroundHint")}</p>
          <ImagePicker
            label={t("upload")}
            onPick={(image) => {
              dispatch({ type: "setPage", page: { background: { image, opacity: 0.5, print: false } } });
            }}
          />
        </>
      )}
    </PropGroup>
  );
}

// ---------------------------------------------------------------------------
// Shared element parts

const ROTATIONS: readonly { value: `${Rotation}`; label: string }[] = [
  { value: "0", label: "0°" },
  { value: "90", label: "90°" },
  { value: "180", label: "180°" },
  { value: "270", label: "270°" },
];

/** Order, duplicate and delete for the selection. */
function SelectionActions({ ids }: { ids: string[] }) {
  const { state, dispatch } = useDesigner();
  const reorder = (to: "front" | "back" | "forward" | "backward") => {
    dispatch({ type: "reorder", ids, to });
  };
  return (
    <>
      <IconButton
        icon={BringToFront}
        label={t("bringFront")}
        onClick={() => {
          reorder("front");
        }}
      />
      <IconButton
        icon={ArrowUp}
        label={t("bringForward")}
        onClick={() => {
          reorder("forward");
        }}
      />
      <IconButton
        icon={ArrowDown}
        label={t("sendBackward")}
        onClick={() => {
          reorder("backward");
        }}
      />
      <IconButton
        icon={SendToBack}
        label={t("sendBack")}
        onClick={() => {
          reorder("back");
        }}
      />
      <span aria-hidden className="mx-1 h-4 w-px bg-line" />
      <IconButton
        icon={CopyPlus}
        label={t("duplicate")}
        onClick={() => {
          dispatch({ type: "paste", elements: cloneElements(state.template, selectedElements(state), 2) });
        }}
      />
      <IconButton
        icon={Trash2}
        label={t("delete")}
        className="hover:bg-danger-soft hover:text-danger"
        onClick={() => {
          dispatch({ type: "remove", ids });
        }}
      />
    </>
  );
}

/** The value all `elements` share for `key`, else `undefined`. */
function common<K extends keyof TemplateElement>(elements: TemplateElement[], key: K): TemplateElement[K] | undefined {
  const [first, ...rest] = elements;
  if (first === undefined) return undefined;
  return rest.every((e) => e[key] === first[key]) ? first[key] : undefined;
}

/** Box position, size and rotation of one or more elements. */
function LayoutGroup({ elements, actions }: { elements: TemplateElement[]; actions: ReactNode }) {
  const { dispatch } = useDesigner();
  const ids = elements.map((e) => e.id);
  const set = (patch: ElementPatch) => {
    dispatch({ type: "update", ids, patch });
  };
  const rotation = common(elements, "rotation") ?? (elements.every((e) => !e.rotation) ? 0 : undefined);
  const box = (key: "xMm" | "yMm" | "widthMm" | "heightMm", label: string, min: number) => (
    <Prop label={label}>
      {(id) => (
        <NumberInput
          id={id}
          value={common(elements, key)}
          min={min}
          max={2000}
          unit={MM}
          onChange={(value) => {
            set({ [key]: value });
          }}
        />
      )}
    </Prop>
  );
  return (
    <PropGroup title={t("layout")} actions={actions}>
      <div className="grid grid-cols-2 gap-2">
        {box("xMm", "X", -1000)}
        {box("yMm", "Y", -1000)}
        {box("widthMm", t("width"), 0.1)}
        {box("heightMm", t("height"), 0.1)}
      </div>
      <Prop label={t("rotation")}>
        {() => (
          <SegmentedControl
            label={t("rotation")}
            value={rotation === undefined ? ("" as `${Rotation}`) : (String(rotation) as `${Rotation}`)}
            options={ROTATIONS}
            onChange={(value) => {
              const next = Number(value) as Rotation;
              set({ rotation: next === 0 ? undefined : next });
            }}
          />
        )}
      </Prop>
    </PropGroup>
  );
}

/** Printing switches of one or more elements. */
function OutputGroup({ elements, single }: { elements: TemplateElement[]; single: TemplateElement | null }) {
  const { dispatch } = useDesigner();
  const ids = elements.map((e) => e.id);
  return (
    <PropGroup title={t("outputGroup")}>
      <SwitchRow
        label={t("hidden")}
        checked={elements.every((e) => e.hidden === true)}
        onChange={(hidden) => {
          dispatch({ type: "update", ids, patch: { hidden: hidden || undefined } });
        }}
      />
      <SwitchRow
        label={t("locked")}
        checked={elements.every((e) => e.locked === true)}
        onChange={(locked) => {
          dispatch({ type: "update", ids, patch: { locked: locked || undefined } });
        }}
      />
      {single && (
        <Prop label={t("visibleIf")} hint={t("visibleIfHint")}>
          {(id, describedBy) => (
            <TextInput
              id={id}
              describedBy={describedBy}
              bind="path"
              mono
              value={single.visibleIf ?? ""}
              onChange={(value) => {
                dispatch({ type: "update", ids, patch: { visibleIf: value.trim() === "" ? undefined : value } });
              }}
            />
          )}
        </Prop>
      )}
    </PropGroup>
  );
}

function MultiProperties({
  elements,
  onCollapse,
}: {
  elements: TemplateElement[];
  onCollapse?: (() => void) | undefined;
}) {
  const ids = elements.map((e) => e.id);
  return (
    <>
      <PanelTitle title={t("selectedCount", { count: elements.length })} onCollapse={onCollapse} />
      <LayoutGroup elements={elements} actions={<SelectionActions ids={ids} />} />
      <OutputGroup elements={elements} single={null} />
    </>
  );
}

// ---------------------------------------------------------------------------
// One element

function ElementProperties({
  element,
  onCollapse,
}: {
  element: TemplateElement;
  onCollapse?: (() => void) | undefined;
}) {
  const { dispatch } = useDesigner();
  const set = (patch: ElementPatch) => {
    dispatch({ type: "update", ids: [element.id], patch });
  };
  return (
    <>
      <PanelTitle title={paletteLabel(paletteItemOf(element))} detail={element.id} onCollapse={onCollapse} />
      <PropGroup title={t("name")}>
        <TextInput
          label={t("layerName")}
          value={element.name ?? ""}
          placeholder={element.id}
          maxLength={100}
          onChange={(name) => {
            set({ name: name === "" ? undefined : name });
          }}
        />
      </PropGroup>
      {element.type === "text" && <TextProperties element={element} set={set} />}
      {element.type === "barcode" && <BarcodeProperties element={element} set={set} />}
      {element.type === "line" && <LineProperties element={element} set={set} />}
      {element.type === "rect" && <RectProperties element={element} set={set} />}
      {element.type === "image" && <ImageProperties element={element} set={set} />}
      {element.type === "table" && <TableProperties element={element} set={set} />}
      <LayoutGroup elements={[element]} actions={<SelectionActions ids={[element.id]} />} />
      <OutputGroup elements={[element]} single={element} />
    </>
  );
}

type Setter = (patch: ElementPatch) => void;

function fontOptions(): SelectOption<FontFamily>[] {
  return [
    { value: "sans", label: t("fontSans") },
    { value: "serif", label: t("fontSerif") },
    { value: "mono", label: t("fontMono") },
  ];
}

function FontRow({
  family,
  size,
  defaultSize,
  maxSize,
  set,
}: {
  family: FontFamily | undefined;
  size: number | undefined;
  defaultSize: number;
  maxSize: number;
  set: Setter;
}) {
  return (
    <div className="grid grid-cols-[1fr_6rem] gap-2">
      <Prop label={t("font")}>
        {(id) => (
          <Select
            id={id}
            className={COMPACT_SELECT}
            value={family ?? "sans"}
            options={fontOptions()}
            onChange={(value) => {
              set({ fontFamily: value === "sans" ? undefined : value });
            }}
          />
        )}
      </Prop>
      <Prop label={t("fontSize")}>
        {(id) => (
          <NumberInput
            id={id}
            value={size ?? defaultSize}
            min={4}
            max={maxSize}
            step={0.5}
            unit={PT}
            onChange={(fontSizePt) => {
              set({ fontSizePt });
            }}
          />
        )}
      </Prop>
    </div>
  );
}

function TextProperties({ element, set }: { element: TextElement; set: Setter }) {
  const fitOptions: SelectOption<NonNullable<TextElement["fit"]>>[] = [
    { value: "clip", label: t("fitClip") },
    { value: "shrink", label: t("fitShrink") },
    { value: "grow", label: t("fitGrow") },
  ];
  return (
    <PropGroup title={t("content")}>
      <Prop label={t("content")} hint={t("contentHint")}>
        {(id, describedBy) => (
          <TextInput
            id={id}
            describedBy={describedBy}
            multiline
            rows={4}
            bind="template"
            maxLength={10_000}
            value={element.text}
            onChange={(text) => {
              set({ text });
            }}
          />
        )}
      </Prop>
      <FontRow
        family={element.fontFamily}
        size={element.fontSizePt}
        defaultSize={10}
        maxSize={200}
        set={set}
      />
      <Prop label={t("style")}>
        {() => (
          <div className="flex items-center gap-1">
            <IconButton
              icon={Bold}
              label={t("bold")}
              pressed={element.bold === true}
              onClick={() => {
                set({ bold: element.bold === true ? undefined : true });
              }}
            />
            <IconButton
              icon={Italic}
              label={t("italic")}
              pressed={element.italic === true}
              onClick={() => {
                set({ italic: element.italic === true ? undefined : true });
              }}
            />
            <IconButton
              icon={Underline}
              label={t("underline")}
              pressed={element.underline === true}
              onClick={() => {
                set({ underline: element.underline === true ? undefined : true });
              }}
            />
          </div>
        )}
      </Prop>
      <div className="flex flex-wrap gap-x-4 gap-y-3">
        <Prop label={t("textAlign")}>
          {() => (
            <SegmentedControl
              compact
              label={t("textAlign")}
              value={element.align ?? "left"}
              options={[
                { value: "left", label: t("alignL"), icon: AlignLeft },
                { value: "center", label: t("alignC"), icon: AlignCenter },
                { value: "right", label: t("alignR"), icon: AlignRight },
                { value: "justify", label: t("alignJ"), icon: AlignJustify },
              ]}
              onChange={(align) => {
                set({ align: align === "left" ? undefined : align });
              }}
            />
          )}
        </Prop>
        <Prop label={t("verticalAlign")}>
          {() => (
            <SegmentedControl
              compact
              label={t("verticalAlign")}
              value={element.verticalAlign ?? "top"}
              options={[
                { value: "top", label: t("vTop"), icon: AlignVerticalJustifyStart },
                { value: "middle", label: t("vMiddle"), icon: AlignVerticalJustifyCenter },
                { value: "bottom", label: t("vBottom"), icon: AlignVerticalJustifyEnd },
              ]}
              onChange={(verticalAlign) => {
                set({ verticalAlign: verticalAlign === "top" ? undefined : verticalAlign });
              }}
            />
          )}
        </Prop>
      </div>
      <div className="grid grid-cols-2 gap-2">
        <Prop label={t("lineHeight")}>
          {(id) => (
            <NumberInput
              id={id}
              value={element.lineHeight ?? 1.2}
              min={0.8}
              max={3}
              step={0.05}
              onChange={(lineHeight) => {
                set({ lineHeight });
              }}
            />
          )}
        </Prop>
        <Prop label={t("letterSpacing")}>
          {(id) => (
            <NumberInput
              id={id}
              value={element.letterSpacingMm ?? 0}
              min={-2}
              max={10}
              unit={MM}
              onChange={(letterSpacingMm) => {
                set({ letterSpacingMm: letterSpacingMm === 0 ? undefined : letterSpacingMm });
              }}
            />
          )}
        </Prop>
      </div>
      <SwitchRow
        label={t("wrap")}
        checked={element.wrap !== false}
        onChange={(wrap) => {
          set({ wrap: wrap ? undefined : false });
        }}
      />
      <Prop label={t("fit")} hint={element.fit === "grow" ? t("fitGrowHint") : undefined}>
        {(id, describedBy) => (
          <Select
            id={id}
            {...(describedBy ? { "aria-describedby": describedBy } : {})}
            className={COMPACT_SELECT}
            value={element.fit ?? "clip"}
            options={fitOptions}
            onChange={(fit) => {
              set({ fit: fit === "clip" ? undefined : fit });
            }}
          />
        )}
      </Prop>
      <Prop label={t("color")}>
        {() => (
          <ColorInput
            label={t("color")}
            value={element.color}
            onChange={(color) => {
              set({ color: color === "#000000" ? undefined : color });
            }}
          />
        )}
      </Prop>
      <Prop label={t("textBackground")}>
        {() => (
          <ColorInput
            label={t("textBackground")}
            allowNone
            value={element.background}
            onChange={(background) => {
              set({ background });
            }}
          />
        )}
      </Prop>
    </PropGroup>
  );
}

const SYMBOLOGIES: readonly { value: BarcodeSymbology; label: string; hint: DesignerMessageKey; twoD: boolean }[] = [
  { value: "code128", label: "Code 128", hint: "hintCode128", twoD: false },
  { value: "code39", label: "Code 39", hint: "hintCode39", twoD: false },
  { value: "code93", label: "Code 93", hint: "hintCode93", twoD: false },
  { value: "codabar", label: "Codabar", hint: "hintCodabar", twoD: false },
  { value: "ean13", label: "EAN-13", hint: "hintEan13", twoD: false },
  { value: "ean8", label: "EAN-8", hint: "hintEan8", twoD: false },
  { value: "upca", label: "UPC-A", hint: "hintUpca", twoD: false },
  { value: "upce", label: "UPC-E", hint: "hintUpce", twoD: false },
  { value: "itf", label: "ITF", hint: "hintItf", twoD: false },
  { value: "itf14", label: "ITF-14", hint: "hintItf14", twoD: false },
  { value: "qrcode", label: "QR Code", hint: "hintQrcode", twoD: true },
  { value: "datamatrix", label: "Data Matrix", hint: "hintDatamatrix", twoD: true },
  { value: "pdf417", label: "PDF417", hint: "hintPdf417", twoD: true },
];

function BarcodeProperties({ element, set }: { element: BarcodeElement; set: Setter }) {
  const symbology = SYMBOLOGIES.find((s) => s.value === element.symbology) ?? SYMBOLOGIES[0];
  const showText = element.showText !== false;
  return (
    <PropGroup title={t("content")}>
      <Prop label={t("symbology")}>
        {(id) => (
          <Select
            id={id}
            className={COMPACT_SELECT}
            value={element.symbology}
            options={SYMBOLOGIES}
            onChange={(value) => {
              set({ symbology: value, errorCorrection: value === "qrcode" ? element.errorCorrection : undefined });
            }}
          />
        )}
      </Prop>
      <Prop label={t("barcodeValue")} hint={symbology ? t(symbology.hint) : undefined}>
        {(id, describedBy) => (
          <TextInput
            id={id}
            describedBy={describedBy}
            bind="template"
            mono
            value={element.value}
            onChange={(value) => {
              set({ value });
            }}
          />
        )}
      </Prop>
      {symbology?.twoD === false && (
        <>
          <SwitchRow
            label={t("showText")}
            checked={showText}
            onChange={(on) => {
              set({ showText: on ? undefined : false });
            }}
          />
          <Prop label={t("textSize")}>
            {(id) => (
              <NumberInput
                id={id}
                value={element.textSizePt ?? 8}
                min={4}
                max={72}
                step={0.5}
                unit={PT}
                disabled={!showText}
                onChange={(textSizePt) => {
                  set({ textSizePt });
                }}
              />
            )}
          </Prop>
        </>
      )}
      {element.symbology === "qrcode" && (
        <Prop label={t("errorCorrection")}>
          {(id) => (
            <Select
              id={id}
              className={COMPACT_SELECT}
              value={element.errorCorrection ?? "M"}
              options={[
                { value: "L", label: t("ecL") },
                { value: "M", label: t("ecM") },
                { value: "Q", label: t("ecQ") },
                { value: "H", label: t("ecH") },
              ]}
              onChange={(errorCorrection) => {
                set({ errorCorrection: errorCorrection === "M" ? undefined : errorCorrection });
              }}
            />
          )}
        </Prop>
      )}
    </PropGroup>
  );
}

function styleOptions(): SelectOption<LineStyle>[] {
  return [
    { value: "solid", label: t("solid") },
    { value: "dashed", label: t("dashed") },
    { value: "dotted", label: t("dotted") },
  ];
}

function StyleSelect({ value, set }: { value: LineStyle | undefined; set: Setter }) {
  return (
    <Prop label={t("lineStyle")}>
      {(id) => (
        <Select
          id={id}
          className={COMPACT_SELECT}
          value={value ?? "solid"}
          options={styleOptions()}
          onChange={(style) => {
            set({ style: style === "solid" ? undefined : style });
          }}
        />
      )}
    </Prop>
  );
}

function LineProperties({ element, set }: { element: LineElement; set: Setter }) {
  return (
    <PropGroup title={t("style")}>
      <Prop label={t("direction")}>
        {() => (
          <SegmentedControl
            label={t("direction")}
            value={element.direction ?? "horizontal"}
            options={[
              { value: "horizontal", label: t("horizontal") },
              { value: "vertical", label: t("vertical") },
            ]}
            onChange={(direction) => {
              set({ direction: direction === "horizontal" ? undefined : direction });
            }}
          />
        )}
      </Prop>
      <div className="grid grid-cols-2 gap-2">
        <Prop label={t("thickness")}>
          {(id) => (
            <NumberInput
              id={id}
              value={element.thicknessMm ?? 0.3}
              min={0.05}
              max={10}
              step={0.05}
              unit={MM}
              onChange={(thicknessMm) => {
                set({ thicknessMm });
              }}
            />
          )}
        </Prop>
        <StyleSelect value={element.style} set={set} />
      </div>
      <Prop label={t("color")}>
        {() => (
          <ColorInput
            label={t("color")}
            value={element.color}
            onChange={(color) => {
              set({ color: color === "#000000" ? undefined : color });
            }}
          />
        )}
      </Prop>
    </PropGroup>
  );
}

function RectProperties({ element, set }: { element: RectElement; set: Setter }) {
  return (
    <PropGroup title={t("style")}>
      <div className="grid grid-cols-2 gap-2">
        <Prop label={t("border")}>
          {(id) => (
            <NumberInput
              id={id}
              value={element.borderMm ?? 0.3}
              min={0}
              max={10}
              step={0.05}
              unit={MM}
              onChange={(borderMm) => {
                set({ borderMm });
              }}
            />
          )}
        </Prop>
        <StyleSelect value={element.style} set={set} />
        <Prop label={t("radius")}>
          {(id) => (
            <NumberInput
              id={id}
              value={element.radiusMm ?? 0}
              min={0}
              max={100}
              unit={MM}
              onChange={(radiusMm) => {
                set({ radiusMm: radiusMm === 0 ? undefined : radiusMm });
              }}
            />
          )}
        </Prop>
      </div>
      <Prop label={t("color")}>
        {() => (
          <ColorInput
            label={t("color")}
            value={element.color}
            onChange={(color) => {
              set({ color: color === "#000000" ? undefined : color });
            }}
          />
        )}
      </Prop>
      <Prop label={t("fill")}>
        {() => (
          <ColorInput
            label={t("fill")}
            allowNone
            value={element.fill}
            onChange={(fill) => {
              set({ fill });
            }}
          />
        )}
      </Prop>
    </PropGroup>
  );
}

function ImageProperties({ element, set }: { element: ImageElement; set: Setter }) {
  const embedded = element.src.startsWith("data:");
  const fitOptions: SelectOption<NonNullable<ImageElement["fit"]>>[] = [
    { value: "contain", label: t("fitContain") },
    { value: "cover", label: t("fitCover") },
    { value: "fill", label: t("fitFill") },
  ];
  return (
    <PropGroup title={t("image")}>
      {embedded ? (
        <div className="flex items-start gap-3">
          <img
            src={element.src}
            alt=""
            className="h-16 w-24 shrink-0 rounded-md border border-line bg-white object-contain"
          />
          <div className="flex min-w-0 flex-col gap-1.5">
            <ImagePicker
              label={t("replace")}
              onPick={(src) => {
                set({ src });
              }}
            />
            <Button
              size="sm"
              variant="dangerGhost"
              icon={X}
              onClick={() => {
                set({ src: "" });
              }}
            >
              {t("remove")}
            </Button>
          </div>
        </div>
      ) : (
        <>
          <ImagePicker
            label={t("upload")}
            onPick={(src) => {
              set({ src });
            }}
          />
          <Prop label={t("imageSource")} hint={t("imageHint")}>
            {(id, describedBy) => (
              <TextInput
                id={id}
                describedBy={describedBy}
                bind="template"
                mono
                placeholder="{{logo}}"
                value={element.src}
                onChange={(src) => {
                  set({ src });
                }}
              />
            )}
          </Prop>
        </>
      )}
      <Prop label={t("imageFit")}>
        {(id) => (
          <Select
            id={id}
            className={COMPACT_SELECT}
            value={element.fit ?? "contain"}
            options={fitOptions}
            onChange={(fit) => {
              set({ fit: fit === "contain" ? undefined : fit });
            }}
          />
        )}
      </Prop>
    </PropGroup>
  );
}

const MAX_COLUMNS = 20;

function TableProperties({ element, set }: { element: TableElement; set: Setter }) {
  const { columns } = element;
  const setColumns = (next: TableColumn[]) => {
    set({ columns: next });
  };
  const setColumn = (index: number, patch: Removable<TableColumn>) => {
    setColumns(columns.map((column, i) => (i === index ? withPatch(column, patch) : column)));
  };
  const moveColumn = (index: number, to: number) => {
    const next = [...columns];
    const [moved] = next.splice(index, 1);
    if (moved === undefined) return;
    next.splice(to, 0, moved);
    setColumns(next);
  };
  const total = Math.round(columns.reduce((sum, column) => sum + column.widthMm, 0) * 10) / 10;
  return (
    <>
      <PropGroup title={t("content")}>
        <Prop label={t("rows")} hint={t("rowsHint")}>
          {(id, describedBy) => (
            <TextInput
              id={id}
              describedBy={describedBy}
              bind="path"
              mono
              value={element.rows}
              onChange={(rows) => {
                set({ rows });
              }}
            />
          )}
        </Prop>
        <SwitchRow
          label={t("showHeader")}
          checked={element.showHeader !== false}
          onChange={(on) => {
            set({ showHeader: on ? undefined : false });
          }}
        />
        <SwitchRow
          label={t("headerBold")}
          checked={element.headerBold !== false}
          disabled={element.showHeader === false}
          onChange={(on) => {
            set({ headerBold: on ? undefined : false });
          }}
        />
        <FontRow
          family={element.fontFamily}
          size={element.fontSizePt}
          defaultSize={9}
          maxSize={72}
          set={set}
        />
        <div className="flex flex-wrap items-end gap-x-4 gap-y-3">
          <Prop label={t("borders")}>
            {() => (
              <SegmentedControl
                label={t("borders")}
                value={element.borders ?? "rows"}
                options={[
                  { value: "none", label: t("bordersNone") },
                  { value: "rows", label: t("bordersRows") },
                  { value: "all", label: t("bordersAll") },
                ]}
                onChange={(borders) => {
                  set({ borders: borders === "rows" ? undefined : borders });
                }}
              />
            )}
          </Prop>
          <Prop label={t("rowHeight")} className="w-24">
            {(id) => (
              <NumberInput
                id={id}
                value={element.rowHeightMm ?? 0}
                min={0}
                max={100}
                unit={MM}
                onChange={(height) => {
                  // 0 is the default (text height); set heights start at 2 mm.
                  set({ rowHeightMm: height === 0 ? undefined : Math.max(2, height) });
                }}
              />
            )}
          </Prop>
        </div>
      </PropGroup>
      <PropGroup
        title={t("columns")}
        actions={
          <IconButton
            icon={Plus}
            label={t("addColumn")}
            disabled={columns.length >= MAX_COLUMNS}
            onClick={() => {
              setColumns([...columns, { header: "", value: "", widthMm: 20 }]);
            }}
          />
        }
      >
        <p className="text-xs leading-4 text-fg-subtle">{t("columnHint")}</p>
        <ol className="flex flex-col gap-2">
          {columns.map((column, index) => (
            <li
              // Columns have no id; the position is their identity while editing.
              key={index}
              className="rounded-lg border border-line bg-surface-2/50 p-2.5 dark:bg-surface-2/40"
            >
              <div className="mb-2 flex items-center justify-between gap-2">
                <span className="text-xs font-medium text-fg-muted">{t("column", { n: index + 1 })}</span>
                <div className="flex items-center">
                  <IconButton
                    icon={ArrowUp}
                    label={t("moveUp")}
                    disabled={index === 0}
                    onClick={() => {
                      moveColumn(index, index - 1);
                    }}
                  />
                  <IconButton
                    icon={ArrowDown}
                    label={t("moveDown")}
                    disabled={index === columns.length - 1}
                    onClick={() => {
                      moveColumn(index, index + 1);
                    }}
                  />
                  <IconButton
                    icon={Trash2}
                    label={t("removeColumn")}
                    disabled={columns.length === 1}
                    className="hover:bg-danger-soft hover:text-danger"
                    onClick={() => {
                      setColumns(columns.filter((_, i) => i !== index));
                    }}
                  />
                </div>
              </div>
              <div className="flex flex-col gap-2">
                <div className="grid grid-cols-2 gap-2">
                  <Prop label={t("columnHeader")}>
                    {(id) => (
                      <TextInput
                        id={id}
                        bind="template"
                        value={column.header}
                        onChange={(header) => {
                          setColumn(index, { header });
                        }}
                      />
                    )}
                  </Prop>
                  <Prop label={t("columnValue")}>
                    {(id) => (
                      <TextInput
                        id={id}
                        bind="template"
                        mono
                        value={column.value}
                        onChange={(value) => {
                          setColumn(index, { value });
                        }}
                      />
                    )}
                  </Prop>
                </div>
                <div className="flex items-end gap-2">
                  <Prop label={t("columnWidth")} className="w-24">
                    {(id) => (
                      <NumberInput
                        id={id}
                        value={column.widthMm}
                        min={1}
                        max={1000}
                        unit={MM}
                        onChange={(widthMm) => {
                          setColumn(index, { widthMm });
                        }}
                      />
                    )}
                  </Prop>
                  <SegmentedControl
                    compact
                    label={t("columnAlign")}
                    value={column.align ?? "left"}
                    options={[
                      { value: "left", label: t("alignL"), icon: AlignLeft },
                      { value: "center", label: t("alignC"), icon: AlignCenter },
                      { value: "right", label: t("alignR"), icon: AlignRight },
                    ]}
                    onChange={(align) => {
                      setColumn(index, { align: align === "left" ? undefined : align });
                    }}
                  />
                </div>
              </div>
            </li>
          ))}
        </ol>
        <div className="flex items-center justify-between gap-2">
          <p className={`text-xs leading-4 ${total === element.widthMm ? "text-fg-subtle" : "text-warning"}`}>
            {t("columnsTotal", { total, width: element.widthMm })}
          </p>
          <Button
            size="sm"
            variant="ghost"
            disabled={total === element.widthMm}
            onClick={() => {
              const each = Math.floor((element.widthMm / columns.length) * 10) / 10;
              const last = Math.round((element.widthMm - each * (columns.length - 1)) * 10) / 10;
              setColumns(columns.map((column, i) => ({ ...column, widthMm: i === columns.length - 1 ? last : each })));
            }}
          >
            {t("fitColumns")}
          </Button>
        </div>
      </PropGroup>
    </>
  );
}
