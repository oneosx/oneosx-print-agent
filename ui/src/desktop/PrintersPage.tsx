import {
  ChevronDown,
  FileOutput,
  Network,
  Pencil,
  Plus,
  Printer as PrinterIcon,
  Star,
  StarOff,
  Trash2,
} from "lucide-react";
import { useEffect, useId, useState, type SubmitEvent } from "react";

import {
  getCapabilities,
  toIpcError,
  type Capabilities,
  type CommandLanguage,
  type IpcError,
  type Printer,
  type PrinterProfile,
} from "../api";
import { t } from "../i18n/desktop";
import { errorText } from "../i18n/errors";
import { useAction } from "./hooks";
import { PrinterStateBadge, profileSummary } from "./status";
import { useStore } from "./store";
import { useToast } from "./toast";
import {
  Badge,
  Button,
  Card,
  ConfirmDialog,
  Dialog,
  EmptyState,
  ErrorMessage,
  Field,
  INPUT_CLASS,
  LoadError,
  LoadingRegion,
  PageHeader,
  Select,
  Skeleton,
} from "./ui";

const LANGUAGES: readonly CommandLanguage[] = ["tspl", "zpl", "escpos", "cpcl", "none"];
const ENCODINGS: readonly string[] = ["gbk", "gb18030", "utf-8", "big5", "shift_jis", "euc-kr", "windows-1252"];
const DEFAULT_PROFILE: PrinterProfile = { language: "tspl", dpi: 203, encoding: "gbk" };
const DEFAULT_PORT = 9100;

type DialogState = { kind: "add" } | { kind: "edit"; printer: Printer } | { kind: "remove"; printer: Printer } | null;

export function PrintersPage() {
  const { state, actions } = useStore();
  const [dialog, setDialog] = useState<DialogState>(null);
  const close = () => {
    setDialog(null);
  };

  return (
    <>
      <PageHeader
        title={t("pagePrinters")}
        actions={
          <Button
            variant="primary"
            icon={Plus}
            onClick={() => {
              setDialog({ kind: "add" });
            }}
          >
            {t("addPrinter")}
          </Button>
        }
      />

      {state.printersLoad.status === "loading" && (
        <LoadingRegion>
          <ul className="flex flex-col gap-3">
            {[0, 1].map((i) => (
              <li key={i}>
                <Card className="flex items-start gap-4 p-4">
                  <Skeleton className="size-10 rounded-lg" />
                  <div className="flex flex-1 flex-col gap-2 pt-0.5">
                    <Skeleton className="h-4 w-48" />
                    <Skeleton className="h-3.5 w-72" />
                  </div>
                  <Skeleton className="h-5.5 w-16 rounded-full" />
                </Card>
              </li>
            ))}
          </ul>
        </LoadingRegion>
      )}
      {state.printersLoad.status === "error" && <LoadError error={state.printersLoad.error} />}
      {state.printersLoad.status === "ready" && state.printers.length === 0 && (
        <EmptyState icon={PrinterIcon} title={t("printersEmpty")} text={t("printersEmptyText")} />
      )}
      {state.printersLoad.status === "ready" && state.printers.length > 0 && (
        <ul className="flex flex-col gap-3">
          {state.printers.map((printer) => (
            <PrinterCard
              key={printer.id}
              printer={printer}
              userDefault={state.settings?.defaultPrinter === printer.id}
              onEdit={() => {
                setDialog({ kind: "edit", printer });
              }}
              onRemove={() => {
                setDialog({ kind: "remove", printer });
              }}
            />
          ))}
        </ul>
      )}

      <PrinterDialog
        open={dialog?.kind === "add" || dialog?.kind === "edit"}
        printer={dialog?.kind === "edit" ? dialog.printer : null}
        onClose={close}
      />
      <ConfirmDialog
        open={dialog?.kind === "remove"}
        icon={Trash2}
        title={t("removePrinterTitle")}
        message={dialog?.kind === "remove" ? t("removePrinterMessage", { name: dialog.printer.name }) : ""}
        confirmLabel={t("remove")}
        onConfirm={() => (dialog?.kind === "remove" ? actions.removePrinter(dialog.printer.id) : Promise.resolve())}
        onClose={close}
      />
    </>
  );
}

function PrinterCard({
  printer,
  userDefault,
  onEdit,
  onRemove,
}: {
  printer: Printer;
  /** Chosen by the user (rather than the OS default), so it can be unset. */
  userDefault: boolean;
  onEdit: () => void;
  onRemove: () => void;
}) {
  const { actions } = useStore();
  const notify = useToast();
  const test = useAction(actions.testPrint);
  const setDefault = useAction(actions.setDefaultPrinter);
  const error = test.error ?? setDefault.error;
  const tspl = printer.profile.language === "tspl";
  const hintId = useId();
  const details = printer.status.details ?? [];
  const spoolerJobs = printer.status.spoolerJobs ?? 0;
  const Icon = printer.kind === "network" ? Network : PrinterIcon;

  return (
    <li>
      <Card className="transition-[border-color] duration-150 hover:border-line-strong">
        <div className="flex items-start gap-4 p-4">
          <span className="flex size-10 shrink-0 items-center justify-center rounded-lg border border-line bg-surface-2 text-fg-muted">
            <Icon className="size-[18px]" strokeWidth={1.8} aria-hidden />
          </span>
          <div className="min-w-0 flex-1">
            <div className="flex min-w-0 items-center gap-2">
              <h2 className="truncate text-sm leading-6 font-semibold text-fg" title={printer.name}>
                {printer.name}
              </h2>
              {printer.isDefault && (
                <Badge tone="accent">
                  <Star className="size-3 fill-current" aria-hidden />
                  {t("defaultPrinter")}
                </Badge>
              )}
            </div>
            <p className="mt-0.5 flex min-w-0 flex-wrap items-center gap-x-1.5 text-xs leading-5 text-fg-muted">
              <span>{printer.kind === "network" ? t("kindNetwork") : t("kindSystem")}</span>
              {printer.address && (
                <>
                  <span className="text-fg-subtle" aria-hidden>
                    ·
                  </span>
                  <span className="font-mono">{printer.address}</span>
                </>
              )}
              <span className="text-fg-subtle" aria-hidden>
                ·
              </span>
              <span>{profileSummary(printer.profile)}</span>
            </p>
            {(details.length > 0 || spoolerJobs > 0) && (
              <div className="mt-2 flex flex-wrap items-center gap-1.5">
                {details.map((detail) => (
                  <Badge key={detail} tone="warning">
                    {t(`detail.${detail}`)}
                  </Badge>
                ))}
                {spoolerJobs > 0 && (
                  <span className="text-xs text-fg-muted tabular-nums">{t("spoolerJobs", { count: spoolerJobs })}</span>
                )}
              </div>
            )}
            <PrinterCapabilities printerId={printer.id} />
          </div>
          <PrinterStateBadge state={printer.status.state} />
        </div>

        {error && <ErrorMessage error={error} className="px-4 pb-3" />}

        <div className="flex flex-wrap items-center gap-1 border-t border-line px-3 py-2">
          <Button
            size="sm"
            variant="ghost"
            icon={FileOutput}
            busy={test.busy}
            disabled={!tspl}
            aria-describedby={tspl ? undefined : hintId}
            onClick={() => {
              setDefault.reset();
              void test.run(printer.id).then((ok) => {
                if (ok) notify(t("testPrintQueued", { printer: printer.name }));
              });
            }}
          >
            {t("testPrint")}
          </Button>
          {userDefault ? (
            <Button
              size="sm"
              variant="ghost"
              icon={StarOff}
              busy={setDefault.busy}
              onClick={() => {
                test.reset();
                void setDefault.run(null);
              }}
            >
              {t("unsetDefault")}
            </Button>
          ) : (
            !printer.isDefault && (
              <Button
                size="sm"
                variant="ghost"
                icon={Star}
                busy={setDefault.busy}
                onClick={() => {
                  test.reset();
                  void setDefault.run(printer.id);
                }}
              >
                {t("setDefault")}
              </Button>
            )
          )}
          <Button size="sm" variant="ghost" icon={Pencil} onClick={onEdit}>
            {t("edit")}
          </Button>
          {printer.kind === "network" && (
            <Button size="sm" variant="dangerGhost" icon={Trash2} onClick={onRemove}>
              {t("remove")}
            </Button>
          )}
          {!tspl && (
            <span id={hintId} className="ml-auto pr-1 text-xs text-fg-subtle">
              {t("testPrintUnsupported")}
            </span>
          )}
        </div>
      </Card>
    </li>
  );
}

type CapabilitiesLoad =
  | { status: "loading" }
  | { status: "ready"; capabilities: Capabilities }
  | { status: "error"; error: IpcError };

function useCapabilities(printerId: string): CapabilitiesLoad {
  const [state, setState] = useState<CapabilitiesLoad>({ status: "loading" });

  useEffect(() => {
    let active = true;
    void getCapabilities(printerId).then(
      (capabilities) => {
        if (active) setState({ status: "ready", capabilities });
      },
      (reason: unknown) => {
        if (active) setState({ status: "error", error: toIpcError(reason) });
      },
    );
    return () => {
      active = false;
    };
  }, [printerId]);

  return state;
}

function PrinterCapabilities({ printerId }: { printerId: string }) {
  const load = useCapabilities(printerId);
  const [expanded, setExpanded] = useState(false);

  if (load.status === "loading") {
    return (
      <div className="mt-2 flex items-center gap-1.5">
        <Skeleton className="h-5.5 w-16 rounded-full" />
        <Skeleton className="h-5.5 w-12 rounded-full" />
      </div>
    );
  }
  if (load.status === "error") {
    return (
      <div className="mt-2">
        <span title={errorText(load.error.code, load.error.message)}>
          <Badge tone="neutral">{t("capabilitiesUnavailable")}</Badge>
        </span>
      </div>
    );
  }

  const { capabilities } = load;
  const { papers } = capabilities;
  const canExpand = capabilities.documents && papers.length > 0;

  return (
    <div className="mt-2">
      <div className="flex flex-wrap items-center gap-1.5">
        {capabilities.documents ? (
          <>
            <Badge tone="info">{t("capDocuments")}</Badge>
            {capabilities.duplex && <Badge tone="neutral">{t("capDuplex")}</Badge>}
            {capabilities.color && <Badge tone="neutral">{t("capColor")}</Badge>}
            {capabilities.customPaper && <Badge tone="neutral">{t("capCustomPaper")}</Badge>}
          </>
        ) : (
          <Badge tone="neutral">{t("noDocuments")}</Badge>
        )}
        {canExpand && (
          <button
            type="button"
            aria-expanded={expanded}
            title={t("papersTitle")}
            onClick={() => {
              setExpanded((open) => !open);
            }}
            className="focus-ring inline-flex h-5.5 cursor-default items-center gap-1 rounded-full bg-surface-2 px-2 text-xs leading-none font-medium text-fg-muted ring-1 ring-line-strong ring-inset transition-colors duration-150 hover:text-fg"
          >
            {t("papersCount", { count: papers.length })}
            <ChevronDown
              className={`size-3.5 transition-transform duration-150 ${expanded ? "rotate-180" : ""}`}
              strokeWidth={1.9}
              aria-hidden
            />
          </button>
        )}
      </div>
      {canExpand && expanded && (
        <ul
          aria-label={t("papersTitle")}
          className="mt-2 flex flex-wrap gap-x-4 gap-y-1.5 rounded-lg border border-line bg-well px-3 py-2"
        >
          {papers.map((paper) => (
            <li key={paper.id} className="flex min-w-0 items-center gap-1.5 text-xs leading-5">
              <span className="truncate text-fg" title={paper.name}>
                {paper.name}
              </span>
              <span className="whitespace-nowrap text-fg-subtle tabular-nums">
                {t("paperSizeValue", { width: paper.widthMm, height: paper.heightMm })}
              </span>
              {paper.id === capabilities.defaultPaper && <Badge tone="accent">{t("defaultPaper")}</Badge>}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function PrinterDialog({
  open,
  printer,
  onClose,
}: {
  open: boolean;
  /** `null` adds a network printer. */
  printer: Printer | null;
  onClose: () => void;
}) {
  const description = !printer
    ? t("printerDialogAddDescription")
    : printer.kind === "system"
      ? t("printerDialogEditSystem")
      : undefined;
  return (
    <Dialog
      open={open}
      onClose={onClose}
      icon={printer ? Pencil : Plus}
      title={printer ? t("printerDialogEdit") : t("printerDialogAdd")}
      {...(description ? { description } : {})}
    >
      <PrinterForm printer={printer} onDone={onClose} onCancel={onClose} />
    </Dialog>
  );
}

interface FormErrors {
  name?: string;
  host?: string;
  port?: string;
  dpi?: string;
  encoding?: string;
}

function parseInteger(text: string, min: number, max: number): number | null {
  const trimmed = text.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const value = Number(trimmed);
  return value >= min && value <= max ? value : null;
}

function PrinterForm({
  printer,
  onDone,
  onCancel,
}: {
  printer: Printer | null;
  onDone: () => void;
  onCancel: () => void;
}) {
  const { actions } = useStore();
  const profile = printer?.profile ?? DEFAULT_PROFILE;
  const editsName = printer === null || printer.kind === "network";

  const [name, setName] = useState(printer?.name ?? "");
  const [host, setHost] = useState("");
  const [port, setPort] = useState(String(DEFAULT_PORT));
  const [language, setLanguage] = useState<CommandLanguage>(profile.language);
  const [dpi, setDpi] = useState(String(profile.dpi));
  const [encoding, setEncoding] = useState(profile.encoding);
  const [submitted, setSubmitted] = useState(false);
  const encodingListId = useId();
  const profileId = useId();

  const save = useAction(async () => {
    const nextProfile: PrinterProfile = {
      language,
      dpi: parseInteger(dpi, 100, 600) ?? profile.dpi,
      encoding: encoding.trim().toLowerCase(),
    };
    if (!printer) {
      await actions.addNetworkPrinter({
        name: name.trim(),
        host: host.trim(),
        port: parseInteger(port, 1, 65535) ?? DEFAULT_PORT,
        profile: nextProfile,
      });
    } else {
      const renamed = editsName && name.trim() !== printer.name;
      await actions.updatePrinter(printer.id, {
        profile: nextProfile,
        ...(renamed ? { name: name.trim() } : {}),
      });
    }
  });

  const errors: FormErrors = {};
  if (editsName && !name.trim()) errors.name = t("validationRequired");
  if (!printer && !host.trim()) errors.host = t("validationRequired");
  if (!printer && parseInteger(port, 1, 65535) === null) errors.port = t("validationPort");
  if (parseInteger(dpi, 100, 600) === null) errors.dpi = t("validationDpi");
  if (!encoding.trim()) errors.encoding = t("validationRequired");
  const valid = Object.keys(errors).length === 0;
  const shown: FormErrors = submitted ? errors : {};

  const onSubmit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    setSubmitted(true);
    if (!valid) return;
    void save.run().then((ok) => {
      if (ok) onDone();
    });
  };

  return (
    <form noValidate onSubmit={onSubmit} className="flex flex-col gap-3">
      {editsName && (
        <Field label={t("printerName")} error={shown.name ?? null}>
          {(control) => (
            <input
              {...control}
              className={INPUT_CLASS}
              value={name}
              maxLength={64}
              autoComplete="off"
              onChange={(e) => {
                setName(e.target.value);
              }}
            />
          )}
        </Field>
      )}
      {!printer && (
        <div className="grid grid-cols-[1fr_7.5rem] gap-3">
          <Field label={t("printerHost")} error={shown.host ?? null}>
            {(control) => (
              <input
                {...control}
                className={`${INPUT_CLASS} font-mono`}
                value={host}
                placeholder="192.168.1.50"
                autoComplete="off"
                spellCheck={false}
                onChange={(e) => {
                  setHost(e.target.value);
                }}
              />
            )}
          </Field>
          <Field label={t("printerPort")} error={shown.port ?? null}>
            {(control) => (
              <input
                {...control}
                className={`${INPUT_CLASS} font-mono tabular-nums`}
                value={port}
                inputMode="numeric"
                onChange={(e) => {
                  setPort(e.target.value);
                }}
              />
            )}
          </Field>
        </div>
      )}

      <fieldset aria-labelledby={profileId} className="flex flex-col gap-3 rounded-xl border border-line bg-well p-4">
        <div>
          <h3 id={profileId} className="text-[13px] font-semibold text-fg">
            {t("printerProfile")}
          </h3>
          <p className="mt-0.5 text-xs text-fg-subtle">{t("profileHint")}</p>
        </div>
        <Field label={t("profileLanguage")}>
          {(control) => (
            <Select
              {...control}
              value={language}
              onChange={(e) => {
                const next = LANGUAGES.find((l) => l === e.target.value);
                if (next) setLanguage(next);
              }}
            >
              {LANGUAGES.map((l) => (
                <option key={l} value={l}>
                  {t(`language.${l}`)}
                </option>
              ))}
            </Select>
          )}
        </Field>
        <div className="grid grid-cols-2 gap-3">
          <Field label={t("profileDpi")} error={shown.dpi ?? null}>
            {(control) => (
              <input
                {...control}
                className={`${INPUT_CLASS} font-mono tabular-nums`}
                value={dpi}
                inputMode="numeric"
                onChange={(e) => {
                  setDpi(e.target.value);
                }}
              />
            )}
          </Field>
          <Field label={t("profileEncoding")} error={shown.encoding ?? null}>
            {(control) => (
              <>
                <input
                  {...control}
                  className={`${INPUT_CLASS} font-mono`}
                  value={encoding}
                  list={encodingListId}
                  autoComplete="off"
                  spellCheck={false}
                  onChange={(e) => {
                    setEncoding(e.target.value);
                  }}
                />
                <datalist id={encodingListId}>
                  {ENCODINGS.map((label) => (
                    <option key={label} value={label} />
                  ))}
                </datalist>
              </>
            )}
          </Field>
        </div>
      </fieldset>

      <ErrorMessage error={save.error} detail />

      {/* The scroll area has 1.5rem bottom padding; -bottom-6 pins the bar to its edge. */}
      <div className="sticky -bottom-6 -mx-6 -mb-6 mt-1 flex justify-end gap-2 border-t border-line bg-well px-6 py-3.5">
        <Button onClick={onCancel} disabled={save.busy}>
          {t("cancel")}
        </Button>
        <Button type="submit" variant="primary" busy={save.busy}>
          {printer ? t("save") : t("add")}
        </Button>
      </div>
    </form>
  );
}
