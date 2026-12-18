import {
  Bluetooth,
  CircleCheck,
  Cloud,
  CloudOff,
  Globe,
  QrCode,
  RefreshCw,
  ShieldOff,
  Smartphone,
  Wifi,
  type LucideIcon,
} from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";

import type { Device, IpcError, Pairing, RelayPairing } from "../api";
import { serverMode, toIpcError } from "../api";
import { t } from "../i18n/desktop";
import { errorText } from "../i18n/errors";
import type { Page } from "./App";
import { CopyButton } from "./CopyButton";
import { formatCountdown, formatDateTime } from "./format";
import { useAction, useNow } from "./hooks";
import { useStore, type Load } from "./store";
import {
  Badge,
  Button,
  Card,
  ConfirmDialog,
  Dialog,
  EmptyState,
  ErrorMessage,
  LoadError,
  LoadingRegion,
  PageHeader,
  Section,
  SegmentedControl,
  Skeleton,
} from "./ui";

type Confirm = { kind: "origin"; origin: string } | { kind: "device"; id: string; name: string } | null;

export function AccessPage({ onNavigate }: { onNavigate: (page: Page) => void }) {
  const { state, actions } = useStore();
  const [confirm, setConfirm] = useState<Confirm>(null);
  const [pairing, setPairing] = useState(false);

  return (
    <>
      <PageHeader title={t("pageAccess")} />

      <Section title={t("originsTitle")}>
        <AccessList
          load={state.originsLoad}
          icon={Globe}
          emptyTitle={t("originsEmpty")}
          emptyText={t("originsEmptyText")}
          items={state.origins.map((origin) => ({
            key: origin.origin,
            title: <span className="font-mono text-[13px]">{origin.origin}</span>,
            tooltip: origin.origin,
            meta: t("approvedAt", { time: formatDateTime(origin.approvedAt) }),
            onRevoke: () => {
              setConfirm({ kind: "origin", origin: origin.origin });
            },
          }))}
        />
      </Section>

      <Section
        title={t("devicesTitle")}
        actions={
          <Button
            variant="primary"
            icon={QrCode}
            onClick={() => {
              setPairing(true);
            }}
          >
            {t("pairDevice")}
          </Button>
        }
      >
        <AccessList
          load={state.devicesLoad}
          icon={Smartphone}
          emptyTitle={t("devicesEmpty")}
          emptyText={t("devicesEmptyText")}
          items={state.devices.map((device) => ({
            key: device.id,
            title: device.relay ? (
              <span className="flex min-w-0 items-center gap-2">
                <span className="truncate">{device.name}</span>
                <Badge tone="info">{t("relayBadge")}</Badge>
              </span>
            ) : (
              device.name
            ),
            tooltip: device.name,
            meta: t("pairedAt", { time: formatDateTime(device.pairedAt) }),
            onRevoke: () => {
              setConfirm({ kind: "device", id: device.id, name: device.name });
            },
          }))}
        />
      </Section>

      <ConfirmDialog
        open={confirm !== null}
        icon={ShieldOff}
        title={confirm?.kind === "device" ? t("revokeDeviceTitle") : t("revokeOriginTitle")}
        message={
          confirm?.kind === "device"
            ? t("revokeDeviceMessage", { name: confirm.name })
            : confirm?.kind === "origin"
              ? t("revokeOriginMessage", { origin: confirm.origin })
              : ""
        }
        confirmLabel={t("revoke")}
        onConfirm={() => {
          if (confirm?.kind === "device") return actions.revokeDevice(confirm.id);
          if (confirm?.kind === "origin") return actions.revokeOrigin(confirm.origin);
          return Promise.resolve();
        }}
        onClose={() => {
          setConfirm(null);
        }}
      />

      <Dialog
        open={pairing}
        onClose={() => {
          setPairing(false);
        }}
        icon={QrCode}
        title={t("pairTitle")}
      >
        <PairFlow
          onDone={() => {
            setPairing(false);
          }}
          onSettings={() => {
            setPairing(false);
            onNavigate("settings");
          }}
        />
      </Dialog>
    </>
  );
}

interface AccessItem {
  key: string;
  title: ReactNode;
  tooltip: string;
  meta: string;
  onRevoke: () => void;
}

function AccessList({
  load,
  icon: Icon,
  emptyTitle,
  emptyText,
  items,
}: {
  load: Load;
  icon: LucideIcon;
  emptyTitle: string;
  emptyText: string;
  items: AccessItem[];
}) {
  if (load.status === "error") return <LoadError error={load.error} />;
  if (load.status === "loading") {
    return (
      <LoadingRegion>
        <Card>
          <div className="flex items-center gap-3 px-4 py-3.5">
            <Skeleton className="size-8 rounded-lg" />
            <div className="flex flex-1 flex-col gap-1.5">
              <Skeleton className="h-4 w-48" />
              <Skeleton className="h-3 w-32" />
            </div>
          </div>
        </Card>
      </LoadingRegion>
    );
  }
  if (items.length === 0) return <EmptyState icon={Icon} title={emptyTitle} text={emptyText} />;
  return (
    <Card>
      <ul className="divide-y divide-line">
        {items.map((item) => (
          <li
            key={item.key}
            className="flex items-center gap-3 px-4 py-3 transition-colors duration-150 first:rounded-t-xl last:rounded-b-xl hover:bg-surface-2/50"
          >
            <span className="flex size-8 shrink-0 items-center justify-center rounded-lg border border-line bg-surface-2 text-fg-muted">
              <Icon className="size-4" strokeWidth={1.8} aria-hidden />
            </span>
            <div className="min-w-0 flex-1">
              <p className="truncate text-sm font-medium text-fg" title={item.tooltip}>
                {item.title}
              </p>
              <p className="text-xs text-fg-subtle tabular-nums">{item.meta}</p>
            </div>
            <Button size="sm" variant="dangerGhost" onClick={item.onRevoke}>
              {t("revoke")}
            </Button>
          </li>
        ))}
      </ul>
    </Card>
  );
}

type PairState =
  | { status: "creating" }
  | { status: "ready"; pairing: Pairing; requestedAt: number }
  | { status: "error"; error: IpcError };

type PairTab = "local" | "relay";

/** Mounted only while the pairing dialog is open: LAN / Bluetooth, or the cloud relay. */
function PairFlow({ onDone, onSettings }: { onDone: () => void; onSettings: () => void }) {
  const [tab, setTab] = useState<PairTab>("local");
  return (
    <div className="flex flex-col gap-5">
      <div className="flex justify-center">
        <SegmentedControl
          label={t("pairTitle")}
          value={tab}
          options={[
            { value: "local", label: t("pairTabLocal"), icon: Wifi },
            { value: "relay", label: t("pairTabRelay"), icon: Cloud },
          ]}
          onChange={setTab}
        />
      </div>
      {tab === "local" ? (
        <LocalPairFlow onDone={onDone} />
      ) : (
        <RelayPairFlow onDone={onDone} onSettings={onSettings} />
      )}
    </div>
  );
}

function PairSuccess({ device, onAnother, onDone }: { device: Device; onAnother: () => void; onDone: () => void }) {
  return (
    <div className="flex flex-col items-center py-6 text-center">
      <span className="mb-4 flex size-14 items-center justify-center rounded-full bg-success-soft ring-1 ring-success-line ring-inset">
        <CircleCheck className="size-7 text-success" strokeWidth={1.8} aria-hidden />
      </span>
      <p role="status" className="text-base font-semibold text-fg">
        {t("pairSuccess", { name: device.name })}
      </p>
      <div className="mt-6 flex gap-2">
        <Button onClick={onAnother}>{t("pairAnother")}</Button>
        <Button variant="primary" onClick={onDone}>
          {t("done")}
        </Button>
      </div>
    </div>
  );
}

type RelayPairState =
  | { status: "creating" }
  | { status: "ready"; pairing: RelayPairing; requestedAt: number }
  | { status: "error"; error: IpcError };

/** A relay pairing link: a phone scans it, a backend uses the copied link with the SDK. */
function RelayPairFlow({ onDone, onSettings }: { onDone: () => void; onSettings: () => void }) {
  const { state, actions } = useStore();
  const connected = state.relay?.status.state === "connected";
  const [generation, setGeneration] = useState(0);
  const [pair, setPair] = useState<RelayPairState>({ status: "creating" });

  useEffect(() => {
    if (!connected) return;
    let current = true;
    const requestedAt = Date.now();
    actions.createRelayPairing().then(
      (pairing) => {
        if (current) setPair({ status: "ready", pairing, requestedAt });
      },
      (reason: unknown) => {
        if (current) setPair({ status: "error", error: toIpcError(reason) });
      },
    );
    return () => {
      current = false;
      setPair({ status: "creating" });
    };
  }, [actions, connected, generation]);

  const regenerate = () => {
    setGeneration((g) => g + 1);
  };

  if (!connected) {
    return (
      <div className="flex flex-col gap-5">
        <div className="flex gap-3 rounded-xl border border-line bg-well p-4 text-sm leading-5 text-fg">
          <CloudOff className="mt-0.5 size-4 shrink-0 text-fg-subtle" aria-hidden />
          <p className="min-w-0">{t("pairRelayOff")}</p>
        </div>
        <div className="flex justify-end gap-2">
          <Button onClick={onDone}>{t("cancel")}</Button>
          <Button variant="primary" data-autofocus onClick={onSettings}>
            {t("goSettings")}
          </Button>
        </div>
      </div>
    );
  }

  if (pair.status === "creating") return <PairingSkeleton />;

  if (pair.status === "error") {
    return (
      <div className="flex flex-col gap-5">
        <ErrorMessage error={pair.error} detail />
        <div className="flex justify-end gap-2">
          <Button onClick={onDone}>{t("close")}</Button>
          <Button variant="primary" icon={RefreshCw} onClick={regenerate}>
            {t("pairNewCode")}
          </Button>
        </div>
      </div>
    );
  }

  const paired = state.devices.find((d) => Date.parse(d.pairedAt) >= pair.requestedAt);
  if (paired) return <PairSuccess device={paired} onAnother={regenerate} onDone={onDone} />;

  return (
    <PairingQr
      description={t("pairRelayDescription")}
      link={pair.pairing.link}
      qrSvg={pair.pairing.qrSvg}
      expiresAt={pair.pairing.expiresAt}
      onRegenerate={regenerate}
    />
  );
}

function LocalPairFlow({ onDone }: { onDone: () => void }) {
  const { state, actions } = useStore();
  const { settings, bluetooth } = state;
  const lanEnabled = settings?.lanEnabled === true;
  const bluetoothReady = bluetooth?.state === "advertising";
  // Bluetooth was switched on and has not settled yet.
  const bluetoothPending =
    settings?.bluetoothEnabled === true && (bluetooth === null || bluetooth.state === "starting");
  const channelOpen = lanEnabled || bluetoothReady;
  const [generation, setGeneration] = useState(0);
  const [pair, setPair] = useState<PairState>({ status: "creating" });
  const enable = useAction(actions.updateSettings);

  // A new code whenever a channel opens or closes, so the QR and link match
  // the channels the phone can use.
  useEffect(() => {
    if (!channelOpen) return;
    let current = true;
    const requestedAt = Date.now();
    actions.createPairing().then(
      (pairing) => {
        if (current) setPair({ status: "ready", pairing, requestedAt });
      },
      (reason: unknown) => {
        if (current) setPair({ status: "error", error: toIpcError(reason) });
      },
    );
    return () => {
      current = false;
      setPair({ status: "creating" });
    };
  }, [actions, channelOpen, lanEnabled, bluetoothReady, generation]);

  const regenerate = () => {
    setGeneration((g) => g + 1);
  };

  if (!settings) {
    return state.settingsLoad.status === "error" ? <LoadError error={state.settingsLoad.error} /> : <PairingSkeleton />;
  }

  if (!channelOpen && bluetoothPending) return <PairingSkeleton />;

  if (!channelOpen) {
    // Bluetooth is on but cannot advertise: offer LAN only, with the reason.
    const bluetoothError = settings.bluetoothEnabled && bluetooth?.state === "unavailable" ? bluetooth.error : null;
    return (
      <div className="flex flex-col gap-5">
        <div className="flex gap-3 rounded-xl border border-warning-line bg-warning-soft p-4 text-sm leading-5 text-fg">
          <Wifi className="mt-0.5 size-4 shrink-0 text-warning" aria-hidden />
          <div className="min-w-0">
            <p>{t("pairChannelsOff")}</p>
            {bluetoothError && (
              <p className="mt-1 text-fg-muted">
                {t("pairBluetoothUnavailable", { reason: errorText(bluetoothError.code, bluetoothError.message) })}
              </p>
            )}
          </div>
        </div>
        <ErrorMessage error={enable.error} detail />
        <div className="flex flex-wrap justify-end gap-2">
          <Button onClick={onDone}>{t("cancel")}</Button>
          {!settings.bluetoothEnabled && (
            <Button
              icon={Bluetooth}
              busy={enable.busy}
              onClick={() => {
                void enable.run({ bluetoothEnabled: true });
              }}
            >
              {t("enableBluetooth")}
            </Button>
          )}
          <Button
            variant="primary"
            icon={Wifi}
            busy={enable.busy}
            data-autofocus
            onClick={() => {
              void enable.run({ lanEnabled: true });
            }}
          >
            {t("enableLan")}
          </Button>
        </div>
      </div>
    );
  }

  if (pair.status === "creating") return <PairingSkeleton />;

  if (pair.status === "error") {
    return (
      <div className="flex flex-col gap-5">
        <ErrorMessage error={pair.error} detail />
        <div className="flex justify-end gap-2">
          <Button onClick={onDone}>{t("close")}</Button>
          <Button variant="primary" icon={RefreshCw} onClick={regenerate}>
            {t("pairNewCode")}
          </Button>
        </div>
      </div>
    );
  }

  const paired = state.devices.find((d) => Date.parse(d.pairedAt) >= pair.requestedAt);
  if (paired) return <PairSuccess device={paired} onAnother={regenerate} onDone={onDone} />;

  const { pairing } = pair;
  return (
    <PairingQr
      description={
        pairing.url ? (serverMode ? t("pairDescriptionServer") : t("pairDescription")) : t("pairDescriptionBluetooth")
      }
      link={pairingLink(pairing)}
      code={pairing.code}
      qrSvg={pairing.qrSvg}
      expiresAt={pairing.expiresAt}
      onRegenerate={regenerate}
    >
      {pairing.bluetoothName && (
        <p className="flex items-center gap-1.5 px-1 text-xs text-fg-muted">
          <Bluetooth className="size-3.5 shrink-0 text-fg-subtle" aria-hidden />
          {t("pairBluetoothName")}
          <span className="font-mono text-fg select-all">{pairing.bluetoothName}</span>
        </p>
      )}
    </PairingQr>
  );
}

/** Same footprint as the QR view, so the dialog does not jump. */
function PairingSkeleton() {
  return (
    <LoadingRegion>
      <div className="flex flex-col items-center gap-4">
        <Skeleton className="h-5 w-64" />
        <Skeleton className="size-[234px] rounded-2xl [@media(max-height:560px)]:size-[188px]" />
        <Skeleton className="h-5 w-40" />
        <Skeleton className="h-[62px] w-full rounded-lg" />
      </div>
    </LoadingRegion>
  );
}

/** What the QR code encodes: the LAN URL when present, else the Bluetooth pairing link. */
function pairingLink(pairing: Pairing): string {
  if (pairing.url) return pairing.url;
  const query = new URLSearchParams({ code: pairing.code });
  if (pairing.bluetoothName) query.set("bt", pairing.bluetoothName);
  return `oneosx-print://pair?${query.toString()}`;
}

function PairingQr({
  description,
  link,
  code,
  qrSvg,
  expiresAt,
  onRegenerate,
  children,
}: {
  description: string;
  /** What the QR code encodes; also copied. */
  link: string;
  /** One-time code shown for manual entry, when available. */
  code?: string;
  qrSvg: string;
  expiresAt: string;
  onRegenerate: () => void;
  /** Extra lines under the link. */
  children?: ReactNode;
}) {
  const now = useNow(1000);
  const remaining = Date.parse(expiresAt) - now.getTime();
  const expired = !(remaining > 0);
  // The SVG is rendered as an image, never injected as markup.
  const src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(qrSvg)}`;

  return (
    <div className="flex flex-col items-center gap-4 [@media(max-height:560px)]:gap-3">
      <p className="text-center text-sm leading-5 text-fg-muted">{description}</p>
      {/* QR codes need a light quiet zone in both themes. */}
      <div className="relative rounded-2xl border border-line bg-[#fdfdfe] p-3.5 elevation-card">
        <img
          src={src}
          alt={t("pairQrAlt", { url: link })}
          width={204}
          height={204}
          className={`size-[204px] transition-opacity duration-200 [@media(max-height:560px)]:size-40 ${expired ? "opacity-10" : ""}`}
        />
        {expired && (
          <div className="absolute inset-0 flex flex-col items-center justify-center gap-3 text-center">
            <p role="status" className="text-sm font-medium text-[#15171c]">
              {t("pairExpired")}
            </p>
            <Button variant="primary" size="sm" icon={RefreshCw} onClick={onRegenerate}>
              {t("pairNewCode")}
            </Button>
          </div>
        )}
      </div>
      <p className={`h-5 text-sm tabular-nums ${expired ? "text-fg-subtle" : "text-fg-muted"}`}>
        {expired ? t("pairExpiredShort") : t("pairExpiresIn", { time: formatCountdown(remaining) })}
      </p>
      <div className="flex w-full flex-col gap-1.5">
        {code && (
          <div
            className={`flex w-full items-center gap-2 rounded-lg border border-line bg-well py-1.5 pr-1.5 pl-3 ${expired ? "opacity-50" : ""}`}
          >
            <div className="min-w-0 flex-1">
              <p className="text-[11px] leading-4 text-fg-subtle">{t("pairCode")}</p>
              <p className="truncate font-mono text-sm font-medium text-fg select-all" title={code}>
                {code}
              </p>
            </div>
            {!expired && <CopyButton text={code} />}
          </div>
        )}
        <div
          className={`flex w-full items-center gap-2 rounded-lg border border-line bg-well py-1.5 pr-1.5 pl-3 ${expired ? "opacity-50" : ""}`}
        >
          <p className="min-w-0 flex-1 truncate font-mono text-xs text-fg select-all" title={link}>
            {link}
          </p>
          {!expired && <CopyButton text={link} />}
        </div>
        {children}
      </div>
    </div>
  );
}
