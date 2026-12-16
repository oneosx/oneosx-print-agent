import { CircleCheck, Globe, QrCode, RefreshCw, ShieldOff, Smartphone, Wifi, type LucideIcon } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";

import type { IpcError, Pairing } from "../api";
import { toIpcError } from "../api";
import { t } from "../i18n/desktop";
import { CopyButton } from "./CopyButton";
import { formatCountdown, formatDateTime } from "./format";
import { useAction, useNow } from "./hooks";
import { useStore, type Load } from "./store";
import {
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
  Skeleton,
} from "./ui";

type Confirm = { kind: "origin"; origin: string } | { kind: "device"; id: string; name: string } | null;

export function AccessPage() {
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
            title: device.name,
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

/** Mounted only while the pairing dialog is open. */
function PairFlow({ onDone }: { onDone: () => void }) {
  const { state, actions } = useStore();
  const lanEnabled = state.settings?.lanEnabled;
  const [generation, setGeneration] = useState(0);
  const [pair, setPair] = useState<PairState>({ status: "creating" });
  const enableLan = useAction(actions.updateSettings);

  useEffect(() => {
    if (lanEnabled !== true) return;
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
  }, [actions, lanEnabled, generation]);

  const regenerate = () => {
    setGeneration((g) => g + 1);
  };

  if (lanEnabled === undefined) {
    return state.settingsLoad.status === "error" ? <LoadError error={state.settingsLoad.error} /> : <PairingSkeleton />;
  }

  if (!lanEnabled) {
    return (
      <div className="flex flex-col gap-5">
        <div className="flex gap-3 rounded-xl border border-warning-line bg-warning-soft p-4 text-sm leading-5 text-fg">
          <Wifi className="mt-0.5 size-4 shrink-0 text-warning" aria-hidden />
          <p>{t("pairLanOff")}</p>
        </div>
        <ErrorMessage error={enableLan.error} detail />
        <div className="flex justify-end gap-2">
          <Button onClick={onDone}>{t("cancel")}</Button>
          <Button
            variant="primary"
            icon={Wifi}
            busy={enableLan.busy}
            data-autofocus
            onClick={() => {
              void enableLan.run({ lanEnabled: true });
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
  if (paired) {
    return (
      <div className="flex flex-col items-center py-6 text-center">
        <span className="mb-4 flex size-14 items-center justify-center rounded-full bg-success-soft ring-1 ring-success-line ring-inset">
          <CircleCheck className="size-7 text-success" strokeWidth={1.8} aria-hidden />
        </span>
        <p role="status" className="text-base font-semibold text-fg">
          {t("pairSuccess", { name: paired.name })}
        </p>
        <div className="mt-6 flex gap-2">
          <Button onClick={regenerate}>{t("pairAnother")}</Button>
          <Button variant="primary" onClick={onDone}>
            {t("done")}
          </Button>
        </div>
      </div>
    );
  }

  return <PairingCode pairing={pair.pairing} onRegenerate={regenerate} />;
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

function PairingCode({ pairing, onRegenerate }: { pairing: Pairing; onRegenerate: () => void }) {
  const now = useNow(1000);
  const remaining = Date.parse(pairing.expiresAt) - now.getTime();
  const expired = !(remaining > 0);
  // The SVG is rendered as an image, never injected as markup.
  const src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(pairing.qrSvg)}`;

  return (
    <div className="flex flex-col items-center gap-4">
      <p className="text-center text-sm leading-5 text-fg-muted">{t("pairDescription")}</p>
      {/* QR codes need a light quiet zone in both themes. */}
      <div className="relative rounded-2xl border border-line bg-[#fdfdfe] p-3.5 elevation-card">
        <img
          src={src}
          alt={t("pairQrAlt", { url: pairing.url })}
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
      <div className={`flex w-full items-center gap-2 rounded-lg border border-line bg-well py-1.5 pr-1.5 pl-3 ${expired ? "opacity-50" : ""}`}>
        <p className="min-w-0 flex-1 truncate font-mono text-xs text-fg select-all" title={pairing.url}>
          {pairing.url}
        </p>
        {!expired && <CopyButton text={pairing.url} />}
      </div>
    </div>
  );
}
