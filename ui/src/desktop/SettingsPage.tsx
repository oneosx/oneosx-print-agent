import { openUrl } from "@tauri-apps/plugin-opener";
import { ArrowUpRight, KeyRound, LogOut } from "lucide-react";
import { useId, useState, type MouseEvent, type ReactNode, type SubmitEvent } from "react";

import { changeAdminPassword, logout, serverMode, type RelayInfo, type SettingsUpdate } from "../api";
import { getStoredLanguage, setStoredLanguage, type Lang } from "../i18n";
import { t } from "../i18n/desktop";
import { useAction } from "./hooks";
import { LANGUAGE_OPTIONS } from "./language";
import { NewPasswordFields, PasswordInput, validateNewPassword } from "./password";
import { bluetoothText, bluetoothTone, relayText, relayTone } from "./status";
import { useStore } from "./store";
import { THEME_OPTIONS, useThemePreference } from "./theme";
import { useToast } from "./toast";
import {
  Badge,
  Button,
  Card,
  Dialog,
  ErrorMessage,
  Field,
  INPUT_CLASS,
  LoadError,
  LoadingRegion,
  PageHeader,
  SegmentedControl,
  Select,
  Skeleton,
  StatusDot,
  Switch,
} from "./ui";

export function SettingsPage() {
  const { state } = useStore();
  const [theme, setTheme] = useThemePreference();
  const appearanceId = useId();

  return (
    <>
      <PageHeader title={t("pageSettings")} />

      <div className="flex flex-col gap-4">
        <Card className="divide-y divide-line">
          <Row titleId={appearanceId} title={t("appearanceTitle")}>
            <SegmentedControl label={t("appearanceTitle")} value={theme} options={THEME_OPTIONS} onChange={setTheme} />
          </Row>
          <LanguageRow />
        </Card>

        {/* How devices reach the agent: LAN, then Bluetooth. The server keeps
            LAN access always on, so it only shows Bluetooth. */}
        <Card className="divide-y divide-line">
          {state.settingsLoad.status === "error" && (
            <div className="p-5">
              <LoadError error={state.settingsLoad.error} />
            </div>
          )}
          {state.settingsLoad.status === "loading" && (
            <LoadingRegion>
              {(serverMode ? [0] : [0, 1]).map((i) => (
                <div key={i} className="flex items-center gap-6 px-5 py-4">
                  <div className="flex flex-1 flex-col gap-2">
                    <Skeleton className="h-4 w-28" />
                    <Skeleton className="h-3.5 w-80 max-w-full" />
                  </div>
                  <Skeleton className="h-6 w-10.5 rounded-full" />
                </div>
              ))}
            </LoadingRegion>
          )}
          {state.settings && (
            <>
              {!serverMode && (
                <ToggleRow
                  title={t("lanTitle")}
                  description={t("lanDescription")}
                  checked={state.settings.lanEnabled}
                  update={(lanEnabled) => ({ lanEnabled })}
                />
              )}
              <div>
                <ToggleRow
                  title={t("bluetoothTitle")}
                  description={t("bluetoothDescription")}
                  checked={state.settings.bluetoothEnabled}
                  update={(bluetoothEnabled) => ({ bluetoothEnabled })}
                />
                {state.bluetooth && state.bluetooth.state !== "off" && (
                  <p
                    role="status"
                    className="-mt-1 flex items-center gap-2 px-5 pb-4 text-[13px] leading-5 text-fg-muted"
                  >
                    <StatusDot tone={bluetoothTone(state.bluetooth)} />
                    <span className="min-w-0 break-words">{bluetoothText(state.bluetooth)}</span>
                  </p>
                )}
              </div>
            </>
          )}
        </Card>

        <RelayCard />

        {/* The app itself. The server has no autostart. */}
        {state.settings && (
          <Card className="divide-y divide-line">
            {!serverMode && state.autostart !== null && (
              <ToggleRow
                title={t("autostartTitle")}
                description={t("autostartDescription")}
                checked={state.autostart}
                update={(autostart) => ({ autostart })}
              />
            )}
            <ToggleRow
              title={t("updateCheckTitle")}
              description={t("updateCheckDescription")}
              checked={state.settings.updateCheck}
              update={(updateCheck) => ({ updateCheck })}
            />
          </Card>
        )}

        {serverMode && <AdminCard />}

        <InfoCard />
      </div>
    </>
  );
}

// Allowed by the desktop capability's opener scope (github.com/oneosx/*).
const RELAY_DOCS = "https://github.com/oneosx/oneosx-print-agent/blob/main/docs/relay.md";

/** Cloud relay: the agent connects out to it, so pages and phones on the internet can reach it. */
function RelayCard() {
  const { state } = useStore();
  const titleId = useId();

  return (
    <Card>
      {state.relayLoad.status === "error" && (
        <div className="p-5">
          <LoadError error={state.relayLoad.error} />
        </div>
      )}
      {state.relayLoad.status === "loading" && (
        <LoadingRegion>
          <div className="flex flex-col gap-3 px-5 py-4">
            <Skeleton className="h-4 w-28" />
            <Skeleton className="h-3.5 w-80 max-w-full" />
            <Skeleton className="h-9 w-full rounded-lg" />
          </div>
        </LoadingRegion>
      )}
      {state.relay && <RelayForm key={state.relay.url ?? ""} relay={state.relay} titleId={titleId} />}
    </Card>
  );
}

/** Keyed by the saved URL, so the field follows changes made elsewhere (another admin session). */
function RelayForm({ relay, titleId }: { relay: RelayInfo; titleId: string }) {
  const { actions } = useStore();
  const notify = useToast();
  const [url, setUrl] = useState(relay.url ?? "");
  const [submitted, setSubmitted] = useState(false);
  const save = useAction(actions.setRelay);
  const descriptionId = useId();
  const urlId = useId();
  const urlErrorId = useId();

  const trimmed = url.trim();
  const changed = trimmed !== (relay.url ?? "");
  const urlError = trimmed === "" || /^https?:\/\/[^\s/?#]+(\/[^\s?#]*)?$/i.test(trimmed) ? null : t("validationRelayUrl");
  // Turning it on needs a saved address.
  const canEnable = relay.url !== null || trimmed !== "";

  const onSubmit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    setSubmitted(true);
    if (urlError || !changed) return;
    // Clearing the address also turns the relay off.
    void save.run(trimmed || null, trimmed !== "" && relay.enabled);
  };

  const openDocs = (event: MouseEvent<HTMLAnchorElement>) => {
    if (serverMode || event.button > 1) return;
    event.preventDefault();
    openUrl(event.currentTarget.href).catch((reason: unknown) => {
      console.warn("cannot open link", reason);
      notify(t("openLinkFailed"), "error");
    });
  };

  return (
    <div>
      <Row titleId={titleId} title={t("relayTitle")} description={t("relayDescription")} descriptionId={descriptionId}>
        <Switch
          checked={relay.enabled}
          disabled={save.busy || !canEnable || (submitted && urlError !== null)}
          labelledBy={titleId}
          describedBy={descriptionId}
          onChange={(enabled) => {
            setSubmitted(true);
            if (urlError) return;
            // Saves a typed address together with the switch.
            void save.run(trimmed || relay.url, enabled);
          }}
        />
      </Row>
      <form noValidate onSubmit={onSubmit} className="-mt-1 flex flex-col gap-2 px-5 pb-4">
        <label htmlFor={urlId} className="sr-only">
          {t("relayUrl")}
        </label>
        <div className="flex gap-2">
          <input
            id={urlId}
            className={`${INPUT_CLASS} font-mono`}
            value={url}
            placeholder="https://relay.example.com"
            autoComplete="off"
            spellCheck={false}
            aria-invalid={submitted && urlError ? true : undefined}
            aria-describedby={submitted && urlError ? urlErrorId : undefined}
            onChange={(e) => {
              setUrl(e.target.value);
            }}
          />
          <Button type="submit" busy={save.busy && changed} disabled={!changed}>
            {t("save")}
          </Button>
        </div>
        {submitted && urlError && (
          <p id={urlErrorId} className="text-xs leading-4 text-danger">
            {urlError}
          </p>
        )}
        <ErrorMessage error={save.error} detail />
        <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-1">
          {relay.status.state !== "off" ? (
            <p role="status" className="flex min-w-0 items-center gap-2 text-[13px] leading-5 text-fg-muted">
              <StatusDot tone={relayTone(relay.status)} pulse={relay.status.state === "connecting"} />
              <span className="min-w-0 break-words">{relayText(relay.status)}</span>
            </p>
          ) : (
            <span />
          )}
          <a
            href={RELAY_DOCS}
            target="_blank"
            rel="noopener noreferrer"
            onClick={openDocs}
            onAuxClick={openDocs}
            className="focus-ring inline-flex cursor-default items-center gap-1 rounded text-[13px] text-accent-text hover:underline"
          >
            {t("relayDocs")}
            <ArrowUpRight className="size-3.5" aria-hidden />
          </a>
        </div>
      </form>
    </div>
  );
}

/** Server mode: the admin password and this browser's session. */
function AdminCard() {
  const [changing, setChanging] = useState(false);
  const signOut = useAction(logout);
  const passwordId = useId();
  const passwordDescriptionId = useId();
  const logoutId = useId();
  const logoutDescriptionId = useId();

  return (
    <>
      <Card className="divide-y divide-line">
        <Row
          titleId={passwordId}
          title={t("adminPasswordTitle")}
          description={t("adminPasswordDescription")}
          descriptionId={passwordDescriptionId}
        >
          <Button
            size="sm"
            icon={KeyRound}
            aria-describedby={passwordDescriptionId}
            onClick={() => {
              setChanging(true);
            }}
          >
            {t("changePassword")}
          </Button>
        </Row>
        <div>
          <Row
            titleId={logoutId}
            title={t("logoutTitle")}
            description={t("logoutDescription")}
            descriptionId={logoutDescriptionId}
          >
            <Button
              size="sm"
              icon={LogOut}
              busy={signOut.busy}
              aria-describedby={logoutDescriptionId}
              onClick={() => {
                void signOut.run();
              }}
            >
              {t("logout")}
            </Button>
          </Row>
          <ErrorMessage error={signOut.error} detail className="-mt-1 px-5 pb-4" />
        </div>
      </Card>
      <ChangePasswordDialog
        open={changing}
        onClose={() => {
          setChanging(false);
        }}
      />
    </>
  );
}

function ChangePasswordDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  return (
    <Dialog
      open={open}
      onClose={onClose}
      icon={KeyRound}
      title={t("changePasswordTitle")}
      description={t("changePasswordDescription")}
      size="sm"
    >
      <ChangePasswordForm onDone={onClose} />
    </Dialog>
  );
}

function ChangePasswordForm({ onDone }: { onDone: () => void }) {
  const notify = useToast();
  const [current, setCurrent] = useState("");
  const [password, setPassword] = useState("");
  const [confirm, setConfirm] = useState("");
  const [submitted, setSubmitted] = useState(false);
  const save = useAction(async () => {
    await changeAdminPassword(current, password);
    notify(t("passwordChanged"));
  });

  const errors = {
    current: current.length === 0 ? t("validationRequired") : null,
    ...validateNewPassword(password, confirm),
  };
  const valid = !errors.current && !errors.password && !errors.confirm;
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
      <Field label={t("passwordCurrent")} error={submitted ? errors.current : null}>
        {(control) => (
          <PasswordInput control={control} value={current} autoComplete="current-password" onChange={setCurrent} />
        )}
      </Field>
      <NewPasswordFields
        password={password}
        confirm={confirm}
        errors={submitted ? errors : null}
        onPassword={setPassword}
        onConfirm={setConfirm}
      />

      <ErrorMessage error={save.error} />

      {/* The scroll area has 1.5rem bottom padding; -bottom-6 pins the bar to its edge. */}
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

function Row({
  titleId,
  title,
  description,
  descriptionId,
  children,
}: {
  titleId: string;
  title: string;
  description?: string;
  descriptionId?: string;
  children: ReactNode;
}) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-x-6 gap-y-2 px-5 py-4">
      <div className="min-w-0 flex-1">
        <h2 id={titleId} className="text-sm leading-5 font-medium text-fg">
          {title}
        </h2>
        {description && (
          <p id={descriptionId} className="mt-0.5 max-w-xl text-[13px] leading-5 text-fg-muted">
            {description}
          </p>
        )}
      </div>
      {children}
    </div>
  );
}

/**
 * The language applies on reload; the window comes back to this page. The
 * desktop keeps it in the agent config; the server's admin page per browser.
 */
function LanguageRow() {
  const { state, actions } = useStore();
  const save = useAction(async (language: Lang | null) => {
    if (serverMode) setStoredLanguage(language);
    else await actions.updateSettings({ language });
    location.reload();
  });
  const titleId = useId();
  const current = serverMode ? getStoredLanguage() : state.settings?.language;

  return (
    <div>
      <Row titleId={titleId} title={t("languageLabel")}>
        <Select
          aria-labelledby={titleId}
          className="w-56 max-w-full"
          value={current ?? ""}
          options={LANGUAGE_OPTIONS}
          disabled={(!serverMode && !state.settings) || save.busy}
          onChange={(value) => {
            void save.run(value === "" ? null : value);
          }}
        />
      </Row>
      <ErrorMessage error={save.error} detail className="-mt-1 px-5 pb-4" />
    </div>
  );
}

function ToggleRow({
  title,
  description,
  checked,
  update,
}: {
  title: string;
  description: string;
  checked: boolean;
  update: (checked: boolean) => SettingsUpdate;
}) {
  const { actions } = useStore();
  const save = useAction(actions.updateSettings);
  const titleId = useId();
  const descriptionId = useId();

  return (
    <div>
      <Row titleId={titleId} title={title} description={description} descriptionId={descriptionId}>
        <Switch
          checked={checked}
          disabled={save.busy}
          labelledBy={titleId}
          describedBy={descriptionId}
          onChange={(next) => {
            void save.run(update(next));
          }}
        />
      </Row>
      <ErrorMessage error={save.error} detail className="-mt-1 px-5 pb-4" />
    </div>
  );
}

function InfoCard() {
  const { state } = useStore();
  const dataDirId = useId();

  if (state.overviewLoad.status === "error") return <LoadError error={state.overviewLoad.error} />;
  const info = state.info;

  return (
    <Card>
      <div className="flex flex-col gap-2 px-5 py-4">
        <div className="flex items-center gap-2">
          <h2 id={dataDirId} className="text-sm leading-5 font-medium text-fg">
            {t("dataDirTitle")}
          </h2>
          {info?.portable && <Badge tone="accent">{t("portableBadge")}</Badge>}
        </div>
        {info ? (
          <>
            {info.portable && <p className="text-[13px] text-fg-muted">{t("portableHint")}</p>}
            <p
              className="truncate rounded-lg border border-line bg-well px-3 py-2 font-mono text-xs text-fg select-all"
              title={info.dataDir}
            >
              {info.dataDir}
            </p>
          </>
        ) : (
          <LoadingRegion>
            <Skeleton className="h-[34px] w-full rounded-lg" />
          </LoadingRegion>
        )}
      </div>
    </Card>
  );
}
