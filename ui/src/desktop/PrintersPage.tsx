import {
  Bluetooth as BluetoothIcon,
  ChevronDown,
  Crosshair,
  EyeOff,
  FileOutput,
  Laptop,
  Network,
  Pencil,
  Plus,
  Printer as PrinterIcon,
  Radar,
  RotateCcw,
  Share2,
  Star,
  StarOff,
  Trash2,
} from "lucide-react";
import { useEffect, useId, useRef, useState, type SubmitEvent } from "react";

import {
  addBluetoothPrinter,
  bluetoothGatt,
  discoverBluetoothPrinters,
  discoverPrinters,
  getCapabilities,
  hiddenPrinters,
  toIpcError,
  type BluetoothGattService,
  type BluetoothPrinter,
  type Capabilities,
  type CommandLanguage,
  type DiscoveredPrinter,
  type HiddenPrinter,
  type IpcError,
  type Media,
  type NetworkProtocol,
  type NewBluetoothPrinter,
  type PeerConnection,
  type Printer,
  type PrinterProfile,
} from "../api";
import { t } from "../i18n/desktop";
import { errorText } from "../i18n/errors";
import { CalibrationDialog, isCalibrated } from "./CalibrationDialog";
import { useAction } from "./hooks";
import { RawPortsSection } from "./RawPorts";
import { PrinterStateBadge, formatMm, mediaSummary, printerProtocol, profileSummary } from "./status";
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
  SegmentedControl,
  Select,
  Skeleton,
} from "./ui";

const LANGUAGES: readonly CommandLanguage[] = ["tspl", "zpl", "escpos", "cpcl", "none"];
const ENCODINGS: readonly string[] = ["gbk", "gb18030", "utf-8", "big5", "shift_jis", "euc-kr", "windows-1252"];
const DEFAULT_PROFILE: PrinterProfile = { language: "tspl", dpi: 203, encoding: "gbk" };
/** Protocols of printers added by address; `agent` printers come from another computer's agent. */
type DirectProtocol = Exclude<NetworkProtocol, "agent" | "bluetooth">;
type PrinterProtocol = Exclude<NetworkProtocol, "agent">;
const PROTOCOLS: readonly DirectProtocol[] = ["raw", "ipp", "ipps"];
/** Mirrors the agent's defaults for `NewNetworkPrinter.port` and `.path`. */
const DEFAULT_PORTS: Record<Exclude<DirectProtocol, "bluetooth">, number> = { raw: 9100, ipp: 631, ipps: 631 };
const DEFAULT_IPP_PATH = "/ipp/print";
/** Label template gap default (`LabelTemplate.gapMm`). */
const DEFAULT_GAP_MM = 3;

type MediaKind = "label" | "roll" | "none";
const MEDIA_KINDS: readonly MediaKind[] = ["label", "roll", "none"];

function mediaKindOf(media: Media | undefined): MediaKind {
  if (!media) return "none";
  return media.heightMm === undefined ? "roll" : "label";
}

type DialogState =
  | { kind: "add" | "peer" }
  | { kind: "edit" | "remove" | "calibrate"; printer: Printer }
  | null;

export function PrintersPage() {
  const { state, actions } = useStore();
  const [dialog, setDialog] = useState<DialogState>(null);
  // Kept after closing so the confirmation keeps its copy while it fades out.
  const [removing, setRemoving] = useState<Printer | null>(null);
  // The live record, so the dialog follows profile changes from events.
  const calibrating =
    dialog?.kind === "calibrate" ? (state.printers.find((p) => p.id === dialog.printer.id) ?? null) : null;
  const hidden = useHiddenPrinters(state.printers);
  const close = () => {
    setDialog(null);
  };
  // The agent cannot delete system printers; it hides them instead.
  const hiding = removing?.kind === "system";

  return (
    <>
      <PageHeader
        title={t("pagePrinters")}
        actions={
          <>
            <Button
              icon={Laptop}
              title={t("peerDialogTitle")}
              onClick={() => {
                setDialog({ kind: "peer" });
              }}
            >
              {t("addFromComputer")}
            </Button>
            <Button
              variant="primary"
              icon={Plus}
              onClick={() => {
                setDialog({ kind: "add" });
              }}
            >
              {t("addPrinter")}
            </Button>
          </>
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
              // Sharing runs on the LAN listener only.
              sharingPaused={state.settings?.lanEnabled === false}
              onEdit={() => {
                setDialog({ kind: "edit", printer });
              }}
              onCalibrate={() => {
                setDialog({ kind: "calibrate", printer });
              }}
              onRemove={() => {
                setRemoving(printer);
                setDialog({ kind: "remove", printer });
              }}
            />
          ))}
        </ul>
      )}
      {state.printersLoad.status === "ready" && <HiddenPrinters printers={hidden} />}

      <RawPortsSection />

      <Dialog
        open={dialog?.kind === "peer"}
        onClose={close}
        icon={Laptop}
        title={t("peerDialogTitle")}
        description={t("peerDialogDescription")}
      >
        <PeerFlow onDone={close} />
      </Dialog>
      <PrinterDialog
        open={dialog?.kind === "add" || dialog?.kind === "edit"}
        printer={dialog?.kind === "edit" ? dialog.printer : null}
        onClose={close}
      />
      <CalibrationDialog open={calibrating !== null} printer={calibrating} onClose={close} />
      <ConfirmDialog
        open={dialog?.kind === "remove"}
        icon={hiding ? EyeOff : Trash2}
        title={hiding ? t("hidePrinterTitle") : t("removePrinterTitle")}
        message={
          removing
            ? t(hiding ? "hidePrinterMessage" : "removePrinterMessage", {
                name: removing.name,
              })
            : ""
        }
        confirmLabel={hiding ? t("hide") : t("remove")}
        onConfirm={() => (dialog?.kind === "remove" ? actions.removePrinter(dialog.printer.id) : Promise.resolve())}
        onClose={close}
      />
    </>
  );
}

/**
 * Hidden system printers the OS still lists. Hiding and restoring always
 * emit a `printers` event, so the list is refetched whenever the printers
 * change.
 */
function useHiddenPrinters(printers: readonly Printer[]): HiddenPrinter[] {
  const [hidden, setHidden] = useState<HiddenPrinter[]>([]);

  useEffect(() => {
    let active = true;
    void hiddenPrinters().then(
      (list) => {
        if (active) setHidden(list);
      },
      () => {
        // Keep the last list; the next `printers` event fetches again.
      },
    );
    return () => {
      active = false;
    };
  }, [printers]);

  return hidden;
}

/** A quiet disclosure under the list for showing hidden printers again. */
function HiddenPrinters({ printers }: { printers: HiddenPrinter[] }) {
  const { actions } = useStore();
  const [expanded, setExpanded] = useState(false);
  const [restoring, setRestoring] = useState<string | null>(null);
  const restore = useAction(actions.restorePrinter);
  const listId = useId();

  if (printers.length === 0) return null;

  return (
    <div className="mt-4">
      <button
        type="button"
        aria-expanded={expanded}
        aria-controls={listId}
        onClick={() => {
          setExpanded((open) => !open);
        }}
        className="focus-ring -ml-1.5 inline-flex h-7 cursor-default items-center gap-1.5 rounded-md px-1.5 text-xs font-medium text-fg-muted transition-colors duration-150 hover:text-fg"
      >
        <EyeOff className="size-3.5" strokeWidth={1.9} aria-hidden />
        {t("hiddenPrinters", { count: printers.length })}
        <ChevronDown
          className={`size-3.5 transition-transform duration-150 ${expanded ? "rotate-180" : ""}`}
          strokeWidth={1.9}
          aria-hidden
        />
      </button>
      {expanded && (
        <Card className="mt-2">
          <ul id={listId} className="divide-y divide-line">
            {printers.map((printer) => (
              <li key={printer.id} className="flex items-center gap-3 py-1.5 pr-2 pl-4">
                <PrinterIcon className="size-4 shrink-0 text-fg-subtle" strokeWidth={1.8} aria-hidden />
                <span className="min-w-0 flex-1 truncate text-sm text-fg-muted" title={printer.name}>
                  {printer.name}
                </span>
                <Button
                  size="sm"
                  variant="ghost"
                  icon={RotateCcw}
                  busy={restore.busy && restoring === printer.id}
                  disabled={restore.busy}
                  onClick={() => {
                    setRestoring(printer.id);
                    void restore.run(printer.id);
                  }}
                >
                  {t("restore")}
                </Button>
              </li>
            ))}
          </ul>
          {restore.error && <ErrorMessage error={restore.error} className="border-t border-line px-4 py-3" />}
        </Card>
      )}
    </div>
  );
}

function PrinterCard({
  printer,
  userDefault,
  sharingPaused,
  onEdit,
  onCalibrate,
  onRemove,
}: {
  printer: Printer;
  /** Chosen by the user (rather than the OS default), so it can be unset. */
  userDefault: boolean;
  /** LAN access is off: shared printers are not offered until it is back on. */
  sharingPaused: boolean;
  onEdit: () => void;
  onCalibrate: () => void;
  onRemove: () => void;
}) {
  const { actions } = useStore();
  const notify = useToast();
  // The profile decides what RAW printers support (language, media).
  const capabilities = useCapabilities(printer.id, JSON.stringify(printer.profile));
  const test = useAction(actions.testPrint);
  const setDefault = useAction(actions.setDefaultPrinter);
  const share = useAction(actions.setPrinterShared);
  const error = test.error ?? setDefault.error ?? share.error;
  const resetErrors = () => {
    test.reset();
    setDefault.reset();
    share.reset();
  };
  const { profile } = printer;
  // Labels in the command language, else the document test page.
  const testable =
    profile.language !== "none" || (capabilities.status === "ready" && capabilities.capabilities.documents);
  const showTestHint = !testable && capabilities.status !== "loading";
  const hintId = useId();
  const details = printer.status.details ?? [];
  const spoolerJobs = printer.status.spoolerJobs ?? 0;
  const protocol = printerProtocol(printer);
  // A printer of another computer's agent: that agent renders and calibrates.
  const remote = protocol === "agent";
  const bluetooth = protocol === "bluetooth";
  const Icon = remote ? Laptop : bluetooth ? BluetoothIcon : printer.kind === "network" ? Network : PrinterIcon;
  // IPP printers print documents themselves; their profile only matters once
  // a command language is set.
  const showProfile = !remote && (!(protocol === "ipp" || protocol === "ipps") || profile.language !== "none");
  const meta = remote
    ? [t("kindAgent")]
    : [
        bluetooth ? t("kindBluetooth") : printer.kind === "network" ? t("kindNetwork") : t("kindSystem"),
        ...(protocol ? [t(`protocol.${protocol}`)] : []),
      ];
  const shared = printer.shared === true;
  // The agent stops advertising a RAW printer whose paper size was removed,
  // and resumes once it is set again.
  const shareNeedsMedia = shared && protocol === "raw" && !profile.media;
  const sharePaused = shared && (sharingPaused || shareNeedsMedia);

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
              {!remote && isCalibrated(profile.calibration) && (
                <Badge tone="neutral">
                  <Crosshair className="size-3" aria-hidden />
                  {t("calibrated")}
                </Badge>
              )}
              {shared && (
                <span title={t("shareHint")}>
                  <Badge tone={sharePaused ? "warning" : "info"}>
                    <Share2 className="size-3" aria-hidden />
                    {sharePaused ? t("sharePaused") : t("sharedBadge")}
                  </Badge>
                </span>
              )}
            </div>
            <p className="mt-0.5 flex min-w-0 flex-wrap items-center gap-x-1.5 text-xs leading-5 text-fg-muted">
              <span>{meta.join(" · ")}</span>
              {printer.address && (
                <>
                  <span className="text-fg-subtle" aria-hidden>
                    ·
                  </span>
                  <span className="font-mono">{printer.address}</span>
                </>
              )}
              {showProfile && (
                <>
                  <span className="text-fg-subtle" aria-hidden>
                    ·
                  </span>
                  <span>{profileSummary(profile)}</span>
                </>
              )}
            </p>
            {!remote && profile.media && (
              <p className="text-xs leading-5 text-fg-muted tabular-nums">{mediaSummary(profile.media)}</p>
            )}
            {sharePaused && (
              <p className="text-xs leading-5 text-fg-muted">
                {t(sharingPaused ? "sharePausedHint" : "sharePausedMediaHint")}
              </p>
            )}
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
            <PrinterCapabilities load={capabilities} />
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
            disabled={!testable}
            aria-describedby={showTestHint ? hintId : undefined}
            onClick={() => {
              resetErrors();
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
                resetErrors();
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
                  resetErrors();
                  void setDefault.run(printer.id);
                }}
              >
                {t("setDefault")}
              </Button>
            )
          )}
          {!bluetooth && (
            <Button
              size="sm"
              variant="ghost"
              icon={Share2}
              busy={share.busy}
              aria-pressed={shared}
              title={t("shareHint")}
              onClick={() => {
                resetErrors();
                void share.run(printer.id, !shared);
              }}
            >
              {shared ? t("unshare") : t("share")}
            </Button>
          )}
          <Button size="sm" variant="ghost" icon={Pencil} onClick={onEdit}>
            {t("edit")}
          </Button>
          {!remote && (
            <Button size="sm" variant="ghost" icon={Crosshair} onClick={onCalibrate}>
              {t("calibrate")}
            </Button>
          )}
          <Button size="sm" variant="dangerGhost" icon={Trash2} onClick={onRemove}>
            {t("remove")}
          </Button>
          {showTestHint && (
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

/** Reloads when `revision` changes (capabilities follow the printer's profile). */
function useCapabilities(printerId: string, revision: string): CapabilitiesLoad {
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
      setState({ status: "loading" });
    };
  }, [printerId, revision]);

  return state;
}

function PrinterCapabilities({ load }: { load: CapabilitiesLoad }) {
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
              {/* Continuous rolls report height 0; their name already says roll. */}
              {paper.heightMm > 0 && (
                <span className="whitespace-nowrap text-fg-subtle tabular-nums">
                  {t("paperSizeValue", { width: formatMm(paper.widthMm), height: formatMm(paper.heightMm) })}
                </span>
              )}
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
  const remote = printer !== null && printerProtocol(printer) === "agent";
  const bluetooth = printer !== null && printerProtocol(printer) === "bluetooth";
  const description = !printer
    ? t("printerDialogAddDescription")
    : remote
      ? t("printerDialogEditAgent")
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
      {printer && remote ? (
        <RenameForm printer={printer} onDone={onClose} />
      ) : printer && bluetooth ? (
        <BluetoothEditForm printer={printer} onDone={onClose} onCancel={onClose} />
      ) : printer ? (
        <PrinterForm printer={printer} onDone={onClose} onCancel={onClose} />
      ) : (
        <AddPrinterFlow onDone={onClose} onCancel={onClose} />
      )}
    </Dialog>
  );
}

/** Printers of another computer: only the name is edited here; that computer keeps the profile. */
function RenameForm({ printer, onDone }: { printer: Printer; onDone: () => void }) {
  const { actions } = useStore();
  const [name, setName] = useState(printer.name);
  const [submitted, setSubmitted] = useState(false);
  const save = useAction(async () => {
    if (name.trim() !== printer.name) await actions.updatePrinter(printer.id, { name: name.trim() });
  });
  const error = name.trim() ? null : t("validationRequired");

  const onSubmit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    setSubmitted(true);
    if (error) return;
    void save.run().then((ok) => {
      if (ok) onDone();
    });
  };

  return (
    <form noValidate onSubmit={onSubmit} className="flex flex-col gap-3">
      <Field label={t("printerName")} error={submitted ? error : null}>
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
      {printer.address && (
        <p className="text-xs text-fg-muted">
          {t("kindAgent")} · <span className="font-mono">{printer.address}</span>
        </p>
      )}
      <ErrorMessage error={save.error} detail />
      <div className="sticky -bottom-6 -mx-6 -mb-6 mt-1 flex justify-end gap-2 border-t border-line bg-well px-6 py-3.5">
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

/** The only link form the agent accepts: `http://<ip>:<port>/m/#pair=<code>`. */
const PEER_LINK = /^http:\/\/[^/\s]+\/m\/#pair=[\w-]+$/;

type PeerState = { step: "link" } | { step: "pick"; connection: PeerConnection; selected: ReadonlySet<string> };

/** Mounted only while the dialog is open: paste the other computer's pairing link, then pick its printers. */
function PeerFlow({ onDone }: { onDone: () => void }) {
  const { actions } = useStore();
  const notify = useToast();
  const [link, setLink] = useState("");
  const [submitted, setSubmitted] = useState(false);
  const [flow, setFlow] = useState<PeerState>({ step: "link" });
  const connect = useAction(async () => {
    const connection = await actions.connectPeer(link.trim());
    setFlow({ step: "pick", connection, selected: new Set() });
  });
  const add = useAction(async (peer: string, printers: string[]) => {
    const added = await actions.addPeerPrinters(peer, printers);
    notify(t("peerPrintersAdded", { count: added.length }));
  });

  if (flow.step === "link") {
    const error = PEER_LINK.test(link.trim()) ? null : t("validationPeerLink");
    const onSubmit = (event: SubmitEvent<HTMLFormElement>) => {
      event.preventDefault();
      setSubmitted(true);
      if (error) return;
      void connect.run();
    };
    return (
      <form noValidate onSubmit={onSubmit} className="flex flex-col gap-3">
        <Field label={t("peerLink")} error={submitted ? error : null}>
          {(control) => (
            <input
              {...control}
              className={`${INPUT_CLASS} font-mono`}
              value={link}
              placeholder="http://192.168.1.20:19100/m/#pair=…"
              autoComplete="off"
              spellCheck={false}
              onChange={(e) => {
                setLink(e.target.value);
              }}
            />
          )}
        </Field>
        <ErrorMessage error={connect.error} detail />
        <div className="sticky -bottom-6 -mx-6 -mb-6 mt-1 flex justify-end gap-2 border-t border-line bg-well px-6 py-3.5">
          <Button onClick={onDone} disabled={connect.busy}>
            {t("cancel")}
          </Button>
          <Button type="submit" variant="primary" busy={connect.busy}>
            {t("peerConnect")}
          </Button>
        </div>
      </form>
    );
  }

  const { connection, selected } = flow;
  const toggle = (id: string, on: boolean) => {
    const next = new Set(selected);
    if (on) next.add(id);
    else next.delete(id);
    setFlow({ step: "pick", connection, selected: next });
  };
  const selectable = connection.printers.some((p) => !p.added);

  return (
    <div className="flex flex-col gap-3">
      <p className="text-[13px] font-medium text-fg">
        {t("peerPrintersTitle")} <span className="font-mono font-normal text-fg-muted">{connection.address}</span>
      </p>
      {connection.printers.length === 0 ? (
        <p role="status" className="rounded-xl border border-line bg-well px-4 py-3 text-xs text-fg-muted">
          {t("peerPrintersEmpty")}
        </p>
      ) : (
        <ul className="max-h-72 divide-y divide-line overflow-y-auto rounded-xl border border-line bg-well">
          {connection.printers.map((printer) => (
            <li key={printer.id}>
              <label
                className={`flex items-center gap-3 px-4 py-2.5 ${printer.added ? "opacity-60" : "hover:bg-surface-2"}`}
              >
                <input
                  type="checkbox"
                  className="focus-ring size-4 shrink-0 accent-accent"
                  checked={printer.added || selected.has(printer.id)}
                  disabled={printer.added || add.busy}
                  onChange={(e) => {
                    toggle(printer.id, e.target.checked);
                  }}
                />
                <span className="min-w-0 flex-1 truncate text-[13px] font-medium text-fg" title={printer.name}>
                  {printer.name}
                </span>
                {printer.added ? (
                  <Badge tone="neutral">{t("discoverAdded")}</Badge>
                ) : (
                  <PrinterStateBadge state={printer.status.state} />
                )}
              </label>
            </li>
          ))}
        </ul>
      )}
      <ErrorMessage error={add.error} detail />
      <div className="sticky -bottom-6 -mx-6 -mb-6 mt-1 flex justify-end gap-2 border-t border-line bg-well px-6 py-3.5">
        {selectable ? (
          <>
            <Button onClick={onDone} disabled={add.busy}>
              {t("cancel")}
            </Button>
            <Button
              variant="primary"
              busy={add.busy}
              disabled={selected.size === 0}
              onClick={() => {
                void add.run(connection.peer, [...selected]).then((ok) => {
                  if (ok) onDone();
                });
              }}
            >
              {t("add")}
            </Button>
          </>
        ) : (
          <Button variant="primary" onClick={onDone}>
            {t("done")}
          </Button>
        )}
      </div>
    </div>
  );
}

interface FormErrors {
  name?: string;
  host?: string;
  port?: string;
  path?: string;
  dpi?: string;
  encoding?: string;
  mediaWidth?: string;
  mediaHeight?: string;
  mediaGap?: string;
}

function parseInteger(text: string, min: number, max: number): number | null {
  const trimmed = text.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const value = Number(trimmed);
  return value >= min && value <= max ? value : null;
}

/** Plain decimal (`80`, `2.5`) within `min..=max`. */
function parseDecimal(text: string, min: number, max: number): number | null {
  const trimmed = text.trim();
  if (!/^\d+(\.\d+)?$/.test(trimmed)) return null;
  const value = Number(trimmed);
  return value >= min && value <= max ? value : null;
}

/** Same bounds as the agent's profile validation. */
const MEDIA_WIDTH_MM = [10, 300] as const;
const MEDIA_HEIGHT_MM = [10, 2000] as const;
const MEDIA_GAP_MM = [0, 20] as const;

/** Splits `host:port` / `[v6]:port` as the agent formats `Printer.address`. */
function splitAddress(address: string): { host: string; port: string } {
  const colon = address.lastIndexOf(":");
  if (colon < 0) return { host: address, port: "" };
  const host = address.slice(0, colon);
  return {
    host: host.startsWith("[") && host.endsWith("]") ? host.slice(1, -1) : host,
    port: address.slice(colon + 1),
  };
}

function AddPrinterFlow({ onDone, onCancel }: { onDone: () => void; onCancel: () => void }) {
  const [mode, setMode] = useState<"network" | "bluetooth">("network");
  return (
    <div className="flex flex-col gap-3">
      <SegmentedControl
        label={t("addPrinter")}
        value={mode}
        options={[
          { value: "network", label: t("addNetworkPrinterMode") },
          { value: "bluetooth", label: t("kindBluetooth") },
        ]}
        onChange={setMode}
      />
      {mode === "network" ? (
        <PrinterForm printer={null} onDone={onDone} onCancel={onCancel} />
      ) : (
        <BluetoothPrinterForm onDone={onDone} onCancel={onCancel} />
      )}
    </div>
  );
}

interface BluetoothProfileDraft {
  language: CommandLanguage;
  dpi: string;
  encoding: string;
  mediaKind: MediaKind;
  mediaWidth: string;
  mediaHeight: string;
  mediaGap: string;
}

type BluetoothProfileErrors = {
  dpi?: string;
  encoding?: string;
  mediaWidth?: string;
  mediaHeight?: string;
  mediaGap?: string;
};

function profileDraft(profile: PrinterProfile): BluetoothProfileDraft {
  return {
    language: profile.language,
    dpi: String(profile.dpi),
    encoding: profile.encoding,
    mediaKind: mediaKindOf(profile.media),
    mediaWidth: profile.media ? formatMm(profile.media.widthMm) : "",
    mediaHeight: profile.media?.heightMm === undefined ? "" : formatMm(profile.media.heightMm),
    mediaGap: formatMm(profile.media?.gapMm ?? DEFAULT_GAP_MM),
  };
}

function draftMedia(draft: BluetoothProfileDraft): Media | undefined {
  if (draft.mediaKind === "none") return undefined;
  const widthMm = parseDecimal(draft.mediaWidth, ...MEDIA_WIDTH_MM);
  if (widthMm === null) return undefined;
  if (draft.mediaKind === "roll") return { widthMm, gapMm: 0 };
  const heightMm = parseDecimal(draft.mediaHeight, ...MEDIA_HEIGHT_MM);
  if (heightMm === null) return undefined;
  const gapMm = parseDecimal(draft.mediaGap, ...MEDIA_GAP_MM);
  if (gapMm === null) return undefined;
  return { widthMm, heightMm, gapMm };
}

function draftErrors(draft: BluetoothProfileDraft): BluetoothProfileErrors {
  const errors: BluetoothProfileErrors = {};
  if (parseInteger(draft.dpi, 100, 600) === null) errors.dpi = t("validationDpi");
  if (!draft.encoding.trim()) errors.encoding = t("validationRequired");
  if (draft.mediaKind !== "none") {
    if (parseDecimal(draft.mediaWidth, ...MEDIA_WIDTH_MM) === null) errors.mediaWidth = t("validationMediaWidth");
    if (draft.mediaKind === "label") {
      if (parseDecimal(draft.mediaHeight, ...MEDIA_HEIGHT_MM) === null) errors.mediaHeight = t("validationMediaHeight");
      if (parseDecimal(draft.mediaGap, ...MEDIA_GAP_MM) === null) errors.mediaGap = t("validationMediaGap");
    }
  }
  return errors;
}

function profileFromDraft(draft: BluetoothProfileDraft, original: PrinterProfile): PrinterProfile {
  const media = draftMedia(draft);
  return {
    language: draft.language,
    dpi: parseInteger(draft.dpi, 100, 600) ?? original.dpi,
    encoding: draft.encoding.trim().toLowerCase(),
    ...(media ? { media } : {}),
    ...(original.calibration ? { calibration: original.calibration } : {}),
  };
}

function BluetoothProfileFields({
  draft,
  onChange,
  errors,
}: {
  draft: BluetoothProfileDraft;
  onChange: (draft: BluetoothProfileDraft) => void;
  errors: BluetoothProfileErrors;
}) {
  const encodingListId = useId();
  const profileId = useId();
  const mediaId = useId();
  const update = (change: Partial<BluetoothProfileDraft>) => {
    onChange({ ...draft, ...change });
  };
  return (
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
            value={draft.language}
            options={LANGUAGES.map((language) => ({ value: language, label: t(`language.${language}`) }))}
            onChange={(language) => {
              update({ language });
            }}
          />
        )}
      </Field>
      <div className="grid grid-cols-2 gap-3">
        <Field label={t("profileDpi")} error={errors.dpi ?? null}>
          {(control) => (
            <input
              {...control}
              className={`${INPUT_CLASS} font-mono tabular-nums`}
              value={draft.dpi}
              inputMode="numeric"
              onChange={(e) => {
                update({ dpi: e.target.value });
              }}
            />
          )}
        </Field>
        <Field label={t("profileEncoding")} error={errors.encoding ?? null}>
          {(control) => (
            <>
              <input
                {...control}
                className={`${INPUT_CLASS} font-mono`}
                value={draft.encoding}
                list={encodingListId}
                autoComplete="off"
                spellCheck={false}
                onChange={(e) => {
                  update({ encoding: e.target.value });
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
      <div role="group" aria-labelledby={mediaId} className="flex flex-col gap-3 border-t border-line pt-3">
        <div className="flex flex-wrap items-start justify-between gap-x-4 gap-y-2">
          <div className="min-w-0">
            <h4 id={mediaId} className="text-[13px] font-semibold text-fg">
              {t("mediaTitle")}
            </h4>
            <p className="mt-0.5 text-xs text-fg-subtle">{t("mediaHint")}</p>
          </div>
          <SegmentedControl
            label={t("mediaKind")}
            value={draft.mediaKind}
            options={MEDIA_KINDS.map((kind) => ({ value: kind, label: t(`mediaKind.${kind}`) }))}
            onChange={(kind) => {
              update({ mediaKind: kind });
            }}
          />
        </div>
        {draft.mediaKind !== "none" && (
          <div className="grid grid-cols-3 gap-3">
            <Field label={t("mediaWidth")} error={errors.mediaWidth ?? null}>
              {(control) => (
                <input
                  {...control}
                  className={`${INPUT_CLASS} font-mono tabular-nums`}
                  value={draft.mediaWidth}
                  placeholder={draft.mediaKind === "roll" ? "72" : "100"}
                  inputMode="decimal"
                  onChange={(e) => {
                    update({ mediaWidth: e.target.value });
                  }}
                />
              )}
            </Field>
            {draft.mediaKind === "label" && (
              <>
                <Field label={t("mediaHeight")} error={errors.mediaHeight ?? null}>
                  {(control) => (
                    <input
                      {...control}
                      className={`${INPUT_CLASS} font-mono tabular-nums`}
                      value={draft.mediaHeight}
                      placeholder="150"
                      inputMode="decimal"
                      onChange={(e) => {
                        update({ mediaHeight: e.target.value });
                      }}
                    />
                  )}
                </Field>
                <Field label={t("mediaGap")} error={errors.mediaGap ?? null}>
                  {(control) => (
                    <input
                      {...control}
                      className={`${INPUT_CLASS} font-mono tabular-nums`}
                      value={draft.mediaGap}
                      inputMode="decimal"
                      onChange={(e) => {
                        update({ mediaGap: e.target.value });
                      }}
                    />
                  )}
                </Field>
              </>
            )}
          </div>
        )}
      </div>
    </fieldset>
  );
}

function BluetoothPrinterForm({ onDone, onCancel }: { onDone: () => void; onCancel: () => void }) {
  const [devices, setDevices] = useState<BluetoothPrinter[]>([]);
  const [scanned, setScanned] = useState(false);
  const [deviceId, setDeviceId] = useState("");
  const [services, setServices] = useState<BluetoothGattService[]>([]);
  const [serviceUuid, setServiceUuid] = useState("");
  const [characteristicUuid, setCharacteristicUuid] = useState("");
  const [name, setName] = useState("");
  const [draft, setDraft] = useState<BluetoothProfileDraft>(() => profileDraft(DEFAULT_PROFILE));
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<IpcError | null>(null);
  const [submitted, setSubmitted] = useState(false);
  const scan = useAction(async () => {
    const found = await discoverBluetoothPrinters(4);
    setScanned(true);
    setDevices(found);
    setDeviceId("");
    setServices([]);
    setServiceUuid("");
    setCharacteristicUuid("");
  });
  const selectDevice = async (id: string) => {
    setDeviceId(id);
    setServices([]);
    setServiceUuid("");
    setCharacteristicUuid("");
    setLoadError(null);
    const found = devices.find((item) => item.deviceId === id);
    setName(found?.name ?? "");
    if (!id) return;
    setLoading(true);
    try {
      setServices(await bluetoothGatt(id));
    } catch (reason) {
      setLoadError(toIpcError(reason));
    } finally {
      setLoading(false);
    }
  };
  const characteristics =
    services
      .find((service) => service.uuid === serviceUuid)
      ?.characteristics.filter((item) => item.write) ?? [];
  const save = useAction(async () => {
    const request: NewBluetoothPrinter = {
      name: name.trim(),
      deviceId,
      serviceUuid,
      characteristicUuid,
      profile: profileFromDraft(draft, DEFAULT_PROFILE),
    };
    await addBluetoothPrinter(request);
  });
  const errors = draftErrors(draft);
  const ready = Boolean(deviceId && name.trim() && serviceUuid && characteristicUuid);
  const valid = ready && Object.keys(errors).length === 0;
  const shown: BluetoothProfileErrors = submitted ? errors : {};

  return (
    <form
      noValidate
      className="flex flex-col gap-3"
      onSubmit={(event) => {
        event.preventDefault();
        setSubmitted(true);
        if (valid) {
          void save.run().then((ok) => {
            if (ok) onDone();
          });
        }
      }}
    >
      <p className="text-xs leading-5 text-fg-subtle">{t("bluetoothPrinterHint")}</p>
      <Button
        type="button"
        icon={Radar}
        busy={scan.busy || loading}
        onClick={() => {
          void scan.run();
        }}
      >
        {devices.length ? t("bluetoothDiscoverAgain") : t("bluetoothDiscover")}
      </Button>
      <ErrorMessage error={scan.error ?? loadError} detail />
      {scanned && devices.length === 0 && !scan.busy && (
        <p role="status" className="rounded-xl border border-line bg-well px-4 py-3 text-xs text-fg-muted">
          {t("bluetoothEmpty")}
        </p>
      )}
      {devices.length > 0 && (
        <Field label={t("bluetoothDevice")}>
          {(control) => (
            <Select
              {...control}
              value={deviceId}
              options={[
                { value: "", label: t("bluetoothScanRequired") },
                ...devices.map((device) => ({ value: device.deviceId, label: device.name })),
              ]}
              onChange={(id) => {
                void selectDevice(id);
              }}
            />
          )}
        </Field>
      )}
      {deviceId && services.length > 0 && (
        <>
          <Field label={t("bluetoothService")}>
            {(control) => (
              <Select
                {...control}
                value={serviceUuid}
                options={[
                  { value: "", label: t("bluetoothGattRequired") },
                  ...services.map((service) => ({ value: service.uuid, label: service.uuid })),
                ]}
                onChange={(uuid) => {
                  setServiceUuid(uuid);
                  setCharacteristicUuid("");
                }}
              />
            )}
          </Field>
          <Field label={t("bluetoothCharacteristic")} error={submitted && !characteristicUuid ? t("bluetoothGattRequired") : null}>
            {(control) => (
              <Select
                {...control}
                value={characteristicUuid}
                options={[
                  { value: "", label: t("bluetoothGattRequired") },
                  ...characteristics.map((characteristic) => ({
                    value: characteristic.uuid,
                    label: characteristic.uuid,
                  })),
                ]}
                onChange={setCharacteristicUuid}
              />
            )}
          </Field>
        </>
      )}
      {deviceId && services.length === 0 && !loading && (
        <p role="status" className="text-xs text-fg-muted">
          {t("bluetoothGattRequired")}
        </p>
      )}
      {deviceId && (
        <>
          <Field label={t("bluetoothDeviceName")} error={submitted && !name.trim() ? t("validationRequired") : null}>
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
          <BluetoothProfileFields draft={draft} onChange={setDraft} errors={shown} />
        </>
      )}
      <ErrorMessage error={save.error} detail />
      <div className="sticky -bottom-6 -mx-6 -mb-6 mt-1 flex justify-end gap-2 border-t border-line bg-well px-6 py-3.5">
        <Button type="button" onClick={onCancel} disabled={save.busy}>
          {t("cancel")}
        </Button>
        <Button type="submit" variant="primary" busy={save.busy} disabled={!ready}>
          {t("add")}
        </Button>
      </div>
    </form>
  );
}

function BluetoothEditForm({
  printer,
  onDone,
  onCancel,
}: {
  printer: Printer;
  onDone: () => void;
  onCancel: () => void;
}) {
  const { actions } = useStore();
  const [name, setName] = useState(printer.name);
  const [draft, setDraft] = useState<BluetoothProfileDraft>(() => profileDraft(printer.profile));
  const [submitted, setSubmitted] = useState(false);
  const save = useAction(async () => {
    await actions.updatePrinter(printer.id, {
      name: name.trim(),
      profile: profileFromDraft(draft, printer.profile),
    });
  });
  const errors = draftErrors(draft);
  const valid = Boolean(name.trim()) && Object.keys(errors).length === 0;
  const shown: BluetoothProfileErrors = submitted ? errors : {};

  return (
    <form
      noValidate
      className="flex flex-col gap-3"
      onSubmit={(event) => {
        event.preventDefault();
        setSubmitted(true);
        if (valid) {
          void save.run().then((ok) => {
            if (ok) onDone();
          });
        }
      }}
    >
      <p className="text-xs leading-5 text-fg-muted">
        {t("bluetoothDevice")}
        {": "}
        <span className="font-mono">{printer.address}</span>
      </p>
      <Field label={t("bluetoothDeviceName")} error={submitted && !name.trim() ? t("validationRequired") : null}>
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
      <BluetoothProfileFields draft={draft} onChange={setDraft} errors={shown} />
      <ErrorMessage error={save.error} detail />
      <div className="sticky -bottom-6 -mx-6 -mb-6 mt-1 flex justify-end gap-2 border-t border-line bg-well px-6 py-3.5">
        <Button type="button" onClick={onCancel} disabled={save.busy}>
          {t("cancel")}
        </Button>
        <Button type="submit" variant="primary" busy={save.busy}>
          {t("save")}
        </Button>
      </div>
    </form>
  );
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
  const adding = printer === null;
  // Network printers: name and connection are editable.
  const network = adding || printer.kind === "network";
  const original = printer?.address ? splitAddress(printer.address) : null;
  const printerKind = printer ? printerProtocol(printer) : null;
  // Agent printers use `RenameForm`.
  const originalProtocol: PrinterProtocol | null = printerKind === "agent" ? null : printerKind;

  const [name, setName] = useState(printer?.name ?? "");
  const [protocol, setProtocol] = useState<DirectProtocol>(originalProtocol === "raw" || originalProtocol === "ipp" || originalProtocol === "ipps" ? originalProtocol : "raw");
  const [host, setHost] = useState(original?.host ?? "");
  const [port, setPort] = useState(original?.port ?? String(DEFAULT_PORTS.raw));
  const [path, setPath] = useState(DEFAULT_IPP_PATH);
  const [language, setLanguage] = useState<CommandLanguage>(profile.language);
  // Untouched profiles of new printers follow the protocol's defaults.
  const [profileTouched, setProfileTouched] = useState(!adding);
  const [dpi, setDpi] = useState(String(profile.dpi));
  const [encoding, setEncoding] = useState(profile.encoding);
  const [mediaKind, setMediaKind] = useState<MediaKind>(mediaKindOf(profile.media));
  const [mediaWidth, setMediaWidth] = useState(profile.media ? formatMm(profile.media.widthMm) : "");
  const [mediaHeight, setMediaHeight] = useState(
    profile.media?.heightMm === undefined ? "" : formatMm(profile.media.heightMm),
  );
  const [mediaGap, setMediaGap] = useState(formatMm(profile.media?.gapMm ?? DEFAULT_GAP_MM));
  const [submitted, setSubmitted] = useState(false);
  const encodingListId = useId();
  const profileId = useId();
  const mediaId = useId();
  const protocolHintId = useId();

  const ipp = protocol !== "raw";
  // Only network printers fed raw commands use media; other profiles keep
  // whatever they had.
  const editsMedia = network && !ipp;
  // The agent does not report an existing IPP printer's path; it is kept
  // unless the printer becomes an IPP printer now.
  const editsPath = ipp && (adding || originalProtocol === "raw");

  const applyProtocol = (next: DirectProtocol) => {
    // Mirror the agent's default profile per protocol (IPP: no command
    // language, utf-8).
    if (!profileTouched) {
      setLanguage(next === "raw" ? DEFAULT_PROFILE.language : "none");
      setEncoding(next === "raw" ? DEFAULT_PROFILE.encoding : "utf-8");
    }
    setProtocol(next);
  };

  const changeProtocol = (next: DirectProtocol) => {
    // Keep a port the user typed; follow the default otherwise.
    if (port.trim() === "" || port.trim() === String(DEFAULT_PORTS[protocol])) {
      setPort(String(DEFAULT_PORTS[next]));
    }
    applyProtocol(next);
  };

  const pick = (found: DiscoveredPrinter) => {
    setName(found.model ?? found.name);
    setHost(found.host);
    setPort(String(found.port));
    setPath(found.path ?? DEFAULT_IPP_PATH);
    applyProtocol(found.protocol);
  };

  const media = (): Media | undefined => {
    if (!editsMedia) return profile.media;
    const widthMm = parseDecimal(mediaWidth, ...MEDIA_WIDTH_MM);
    if (mediaKind === "none" || widthMm === null) return undefined;
    if (mediaKind === "roll") return { widthMm, gapMm: 0 };
    const heightMm = parseDecimal(mediaHeight, ...MEDIA_HEIGHT_MM) ?? undefined;
    const gapMm = parseDecimal(mediaGap, ...MEDIA_GAP_MM) ?? DEFAULT_GAP_MM;
    return heightMm === undefined ? undefined : { widthMm, heightMm, gapMm };
  };

  const save = useAction(async () => {
    const nextMedia = media();
    const nextProfile: PrinterProfile = {
      language,
      dpi: parseInteger(dpi, 100, 600) ?? profile.dpi,
      encoding: encoding.trim().toLowerCase(),
      ...(nextMedia ? { media: nextMedia } : {}),
      // Edited in the calibration dialog; the update replaces the whole profile.
      ...(profile.calibration ? { calibration: profile.calibration } : {}),
    };
    const nextPort = parseInteger(port, 1, 65535) ?? DEFAULT_PORTS[protocol];
    if (!printer) {
      await actions.addNetworkPrinter({
        name: name.trim(),
        host: host.trim(),
        port: nextPort,
        protocol,
        ...(ipp ? { path: path.trim() } : {}),
        // IPP printers left at the defaults get the agent's IPP profile,
        // which uses the printer's own resolution.
        ...(ipp && !profileTouched ? {} : { profile: nextProfile }),
      });
    } else {
      const changed = network && original !== null;
      const hostChanged = changed && host.trim() !== original.host;
      const portChanged = changed && String(nextPort) !== original.port;
      const protocolChanged = network && protocol !== originalProtocol;
      await actions.updatePrinter(printer.id, {
        profile: nextProfile,
        ...(network && name.trim() !== printer.name ? { name: name.trim() } : {}),
        ...(hostChanged ? { host: host.trim() } : {}),
        ...(portChanged || protocolChanged ? { port: nextPort } : {}),
        ...(protocolChanged ? { protocol } : {}),
        ...(protocolChanged && editsPath ? { path: path.trim() } : {}),
      });
    }
  });

  const errors: FormErrors = {};
  if (network && !name.trim()) errors.name = t("validationRequired");
  if (network && !host.trim()) errors.host = t("validationRequired");
  if (network && parseInteger(port, 1, 65535) === null) errors.port = t("validationPort");
  if (editsPath && !/^\/\S*$/.test(path.trim())) errors.path = t("validationPath");
  if (parseInteger(dpi, 100, 600) === null) errors.dpi = t("validationDpi");
  if (!encoding.trim()) errors.encoding = t("validationRequired");
  if (editsMedia && mediaKind !== "none") {
    if (parseDecimal(mediaWidth, ...MEDIA_WIDTH_MM) === null) errors.mediaWidth = t("validationMediaWidth");
    if (mediaKind === "label") {
      if (parseDecimal(mediaHeight, ...MEDIA_HEIGHT_MM) === null) errors.mediaHeight = t("validationMediaHeight");
      if (parseDecimal(mediaGap, ...MEDIA_GAP_MM) === null) errors.mediaGap = t("validationMediaGap");
    }
  }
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
      {adding && <Discovery onPick={pick} />}

      {network && (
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
      {network && (
        <>
          <div className="flex flex-col gap-1.5">
            <span className="text-[13px] font-medium text-fg">
              {t("printerProtocol")}
            </span>
            <div aria-describedby={protocolHintId} className="flex">
              <SegmentedControl
                label={t("printerProtocol")}
                value={protocol}
                options={PROTOCOLS.map((p) => ({ value: p, label: t(`protocolOption.${p}`) }))}
                onChange={changeProtocol}
              />
            </div>
            <p id={protocolHintId} className="text-xs leading-4 text-fg-subtle">
              {t(`protocolHint.${protocol}`)}
            </p>
          </div>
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
          {editsPath && (
            <Field label={t("printerPath")} error={shown.path ?? null}>
              {(control) => (
                <input
                  {...control}
                  className={`${INPUT_CLASS} font-mono`}
                  value={path}
                  placeholder={DEFAULT_IPP_PATH}
                  autoComplete="off"
                  spellCheck={false}
                  onChange={(e) => {
                    setPath(e.target.value);
                  }}
                />
              )}
            </Field>
          )}
        </>
      )}

      <fieldset aria-labelledby={profileId} className="flex flex-col gap-3 rounded-xl border border-line bg-well p-4">
        <div>
          <h3 id={profileId} className="text-[13px] font-semibold text-fg">
            {t("printerProfile")}
          </h3>
          <p className="mt-0.5 text-xs text-fg-subtle">{ipp ? t("profileHintIpp") : t("profileHint")}</p>
        </div>
        <Field label={t("profileLanguage")}>
          {(control) => (
            <Select
              {...control}
              value={language}
              options={LANGUAGES.map((l) => ({ value: l, label: t(`language.${l}`) }))}
              onChange={(next) => {
                setLanguage(next);
                setProfileTouched(true);
              }}
            />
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
                  setProfileTouched(true);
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
                    setProfileTouched(true);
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

        {editsMedia && (
          <div role="group" aria-labelledby={mediaId} className="flex flex-col gap-3 border-t border-line pt-3">
            <div className="flex flex-wrap items-start justify-between gap-x-4 gap-y-2">
              <div className="min-w-0">
                <h4 id={mediaId} className="text-[13px] font-semibold text-fg">
                  {t("mediaTitle")}
                </h4>
                <p className="mt-0.5 text-xs text-fg-subtle">{t("mediaHint")}</p>
              </div>
              <SegmentedControl
                label={t("mediaKind")}
                value={mediaKind}
                options={MEDIA_KINDS.map((kind) => ({ value: kind, label: t(`mediaKind.${kind}`) }))}
                onChange={setMediaKind}
              />
            </div>
            {mediaKind !== "none" && (
              <div className="grid grid-cols-3 gap-3">
                <Field label={t("mediaWidth")} error={shown.mediaWidth ?? null}>
                  {(control) => (
                    <input
                      {...control}
                      className={`${INPUT_CLASS} font-mono tabular-nums`}
                      value={mediaWidth}
                      placeholder={mediaKind === "roll" ? "72" : "100"}
                      inputMode="decimal"
                      onChange={(e) => {
                        setMediaWidth(e.target.value);
                      }}
                    />
                  )}
                </Field>
                {mediaKind === "label" && (
                  <>
                    <Field label={t("mediaHeight")} error={shown.mediaHeight ?? null}>
                      {(control) => (
                        <input
                          {...control}
                          className={`${INPUT_CLASS} font-mono tabular-nums`}
                          value={mediaHeight}
                          placeholder="150"
                          inputMode="decimal"
                          onChange={(e) => {
                            setMediaHeight(e.target.value);
                          }}
                        />
                      )}
                    </Field>
                    <Field label={t("mediaGap")} error={shown.mediaGap ?? null}>
                      {(control) => (
                        <input
                          {...control}
                          className={`${INPUT_CLASS} font-mono tabular-nums`}
                          value={mediaGap}
                          inputMode="decimal"
                          onChange={(e) => {
                            setMediaGap(e.target.value);
                          }}
                        />
                      )}
                    </Field>
                  </>
                )}
              </div>
            )}
          </div>
        )}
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

type DiscoveryState =
  | { status: "idle" }
  | { status: "searching" }
  | { status: "done"; printers: DiscoveredPrinter[] }
  | { status: "error"; error: IpcError };

/** mDNS search on demand (it may raise a firewall prompt); results fill the form. */
function Discovery({ onPick }: { onPick: (printer: DiscoveredPrinter) => void }) {
  const [state, setState] = useState<DiscoveryState>({ status: "idle" });
  const mounted = useRef(true);
  const titleId = useId();

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const search = () => {
    setState({ status: "searching" });
    discoverPrinters().then(
      (printers) => {
        if (mounted.current) setState({ status: "done", printers });
      },
      (reason: unknown) => {
        if (mounted.current) setState({ status: "error", error: toIpcError(reason) });
      },
    );
  };

  const searching = state.status === "searching";

  return (
    <section aria-labelledby={titleId} className="rounded-xl border border-line bg-well">
      <div className="flex items-center justify-between gap-3 px-4 py-3">
        <div className="min-w-0">
          <h3 id={titleId} className="text-[13px] font-semibold text-fg">
            {t("discoverTitle")}
          </h3>
          <p className="mt-0.5 text-xs text-fg-subtle">{t("discoverHint")}</p>
        </div>
        <Button size="sm" icon={Radar} busy={searching} onClick={search}>
          {state.status === "idle" ? t("discover") : t("discoverAgain")}
        </Button>
      </div>
      {searching && (
        <p role="status" className="border-t border-line px-4 py-3 text-xs text-fg-muted">
          {t("discoverSearching")}
        </p>
      )}
      {state.status === "error" && (
        <ErrorMessage error={state.error} detail className="border-t border-line px-4 py-3" />
      )}
      {state.status === "done" && state.printers.length === 0 && (
        <p role="status" className="border-t border-line px-4 py-3 text-xs text-fg-muted">
          {t("discoverEmpty")}
        </p>
      )}
      {state.status === "done" && state.printers.length > 0 && (
        <ul className="max-h-44 divide-y divide-line overflow-y-auto border-t border-line">
          {state.printers.map((found) => {
            const title = found.model ?? found.name;
            return (
              <li key={`${found.protocol}://${found.host}:${String(found.port)}`}>
                <button
                  type="button"
                  disabled={found.added}
                  aria-label={t("discoverUse", { name: title })}
                  onClick={() => {
                    onPick(found);
                  }}
                  className="focus-ring flex w-full cursor-default items-center gap-3 px-4 py-2.5 text-left transition-colors duration-150 hover:bg-surface-2 disabled:opacity-60 disabled:hover:bg-transparent"
                >
                  <Network className="size-4 shrink-0 text-fg-subtle" strokeWidth={1.8} aria-hidden />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-[13px] font-medium text-fg" title={title}>
                      {title}
                    </span>
                    <span className="block truncate font-mono text-xs text-fg-muted">
                      {`${found.host}:${String(found.port)}${found.protocol === "raw" ? "" : (found.path ?? "")}`}
                    </span>
                  </span>
                  {found.added ? (
                    <Badge tone="neutral">{t("discoverAdded")}</Badge>
                  ) : (
                    <Badge tone="info">{t(`protocol.${found.protocol}`)}</Badge>
                  )}
                </button>
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}
