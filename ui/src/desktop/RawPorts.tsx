// Virtual network printers: the agent listens on a RAW TCP port (9100 style)
// and prints what it receives, unchanged, on a chosen printer.

import { EthernetPort, Plus, Trash2 } from "lucide-react";
import { useId, useState, type SubmitEvent } from "react";

import type { RawPort } from "../api";
import { t } from "../i18n/desktop";
import { useAction } from "./hooks";
import { RawPortStateBadge } from "./status";
import { useStore } from "./store";
import {
  Button,
  Card,
  ConfirmDialog,
  Dialog,
  EmptyState,
  ErrorMessage,
  Field,
  INPUT_CLASS,
  LoadError,
  Section,
  Select,
  Switch,
} from "./ui";

const DEFAULT_PORT = 9100;

export function RawPortsSection() {
  const { state, actions } = useStore();
  const [adding, setAdding] = useState(false);
  const [removing, setRemoving] = useState<RawPort | null>(null);
  const [confirming, setConfirming] = useState(false);

  return (
    <div className="mt-8">
      <Section
        title={t("rawPortsTitle")}
        description={t("rawPortsDescription")}
        actions={
          <Button
            icon={Plus}
            disabled={state.printers.length === 0}
            onClick={() => {
              setAdding(true);
            }}
          >
            {t("rawPortAdd")}
          </Button>
        }
      >
        {state.rawPortsLoad.status === "error" && <LoadError error={state.rawPortsLoad.error} />}
        {state.rawPortsLoad.status === "ready" && state.rawPorts.length === 0 && (
          <EmptyState icon={EthernetPort} title={t("rawPortsEmpty")} text={t("rawPortsEmptyText")} />
        )}
        {state.rawPorts.length > 0 && (
          <Card>
            <ul className="divide-y divide-line">
              {state.rawPorts.map((port) => (
                <RawPortRow
                  key={port.id}
                  port={port}
                  onRemove={() => {
                    setRemoving(port);
                    setConfirming(true);
                  }}
                />
              ))}
            </ul>
          </Card>
        )}
      </Section>

      <Dialog
        open={adding}
        onClose={() => {
          setAdding(false);
        }}
        icon={EthernetPort}
        title={t("rawPortDialogTitle")}
        description={t("rawPortDialogDescription")}
      >
        <RawPortForm
          onDone={() => {
            setAdding(false);
          }}
        />
      </Dialog>
      <ConfirmDialog
        open={confirming}
        icon={Trash2}
        title={t("rawPortRemoveTitle")}
        message={removing ? t("rawPortRemoveMessage", { port: removing.port }) : ""}
        confirmLabel={t("remove")}
        onConfirm={() => (removing ? actions.removeRawPort(removing.id) : Promise.resolve())}
        onClose={() => {
          setConfirming(false);
        }}
      />
    </div>
  );
}

function RawPortRow({ port, onRemove }: { port: RawPort; onRemove: () => void }) {
  const scope = port.lan ? t("rawPortLan") : t("rawPortLocal");
  return (
    <li className="flex items-center gap-3 px-4 py-3 first:rounded-t-xl last:rounded-b-xl">
      <span className="flex size-8 shrink-0 items-center justify-center rounded-lg border border-line bg-surface-2 text-fg-muted">
        <EthernetPort className="size-4" strokeWidth={1.8} aria-hidden />
      </span>
      <div className="min-w-0 flex-1">
        <p className="flex min-w-0 items-center gap-1.5 text-sm font-medium text-fg">
          <span className="shrink-0 font-mono tabular-nums">{t("rawPortName", { port: port.port })}</span>
          <span className="text-fg-subtle" aria-hidden>
            →
          </span>
          {port.printerName === null ? (
            <span className="truncate text-warning">{t("rawPortPrinterMissing")}</span>
          ) : (
            <span className="truncate" title={port.printerName}>
              {port.printerName}
            </span>
          )}
        </p>
        <p className="text-xs text-fg-subtle">
          {port.status.state === "inactive" ? `${scope} · ${t("rawPortInactiveHint")}` : scope}
        </p>
      </div>
      <RawPortStateBadge status={port.status} />
      <Button size="sm" variant="dangerGhost" onClick={onRemove}>
        {t("remove")}
      </Button>
    </li>
  );
}

function RawPortForm({ onDone }: { onDone: () => void }) {
  const { state, actions } = useStore();
  const initialPrinter = state.printers.find((p) => p.isDefault) ?? state.printers[0];
  const [port, setPort] = useState(String(DEFAULT_PORT));
  const [printer, setPrinter] = useState(initialPrinter?.id ?? "");
  const [lan, setLan] = useState(false);
  const [submitted, setSubmitted] = useState(false);
  const lanId = useId();
  const lanHintId = useId();
  const save = useAction(async (next: number) => {
    await actions.addRawPort({ port: next, printer, lan });
  });

  const trimmed = port.trim();
  const portNumber = /^\d+$/.test(trimmed) ? Number(trimmed) : NaN;
  const portValid = portNumber >= 1 && portNumber <= 65535;
  const taken = state.rawPorts.some((p) => p.port === portNumber);
  const portError = !portValid ? t("validationPort") : taken ? t("validationPortTaken") : null;
  const printerError = printer ? null : t("validationRequired");

  const onSubmit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    setSubmitted(true);
    if (portError || printerError) return;
    void save.run(portNumber).then((ok) => {
      if (ok) onDone();
    });
  };

  return (
    <form noValidate onSubmit={onSubmit} className="flex flex-col gap-3">
      <div className="grid grid-cols-[7.5rem_1fr] gap-3">
        <Field label={t("printerPort")} error={submitted ? portError : null}>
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
        <Field label={t("rawPortPrinter")} error={submitted ? printerError : null}>
          {(control) => (
            <Select
              {...control}
              value={printer}
              options={state.printers.map((p) => ({ value: p.id, label: p.name }))}
              onChange={setPrinter}
            />
          )}
        </Field>
      </div>
      <div className="flex items-center justify-between gap-4 rounded-xl border border-line bg-well px-4 py-3">
        <div className="min-w-0">
          <p id={lanId} className="text-[13px] font-medium text-fg">
            {t("rawPortLanLabel")}
          </p>
          <p id={lanHintId} className="mt-0.5 text-xs text-fg-subtle">
            {t("rawPortLanHint")}
          </p>
        </div>
        <Switch checked={lan} onChange={setLan} labelledBy={lanId} describedBy={lanHintId} />
      </div>
      <ErrorMessage error={save.error} detail />
      {/* The scroll area has 1.5rem bottom padding; -bottom-6 pins the bar to its edge. */}
      <div className="sticky -bottom-6 -mx-6 -mb-6 mt-1 flex justify-end gap-2 border-t border-line bg-well px-6 py-3.5">
        <Button onClick={onDone} disabled={save.busy}>
          {t("cancel")}
        </Button>
        <Button type="submit" variant="primary" busy={save.busy}>
          {t("add")}
        </Button>
      </div>
    </form>
  );
}
