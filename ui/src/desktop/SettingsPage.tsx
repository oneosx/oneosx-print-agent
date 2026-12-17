import { useId, type ReactNode } from "react";

import type { SettingsUpdate } from "../api";
import { isLang, LANGUAGES, languageName, resolveLanguage, type Lang } from "../i18n";
import { t } from "../i18n/desktop";
import { useAction } from "./hooks";
import { bluetoothText, bluetoothTone } from "./status";
import { useStore } from "./store";
import { THEME_OPTIONS, useThemePreference } from "./theme";
import {
  Badge,
  Card,
  ErrorMessage,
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

        <Card className="divide-y divide-line">
          {state.settingsLoad.status === "error" && (
            <div className="p-5">
              <LoadError error={state.settingsLoad.error} />
            </div>
          )}
          {state.settingsLoad.status === "loading" && (
            <LoadingRegion>
              {[0, 1].map((i) => (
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
          {state.settings && state.autostart !== null && (
            <>
              <ToggleRow
                title={t("lanTitle")}
                description={t("lanDescription")}
                checked={state.settings.lanEnabled}
                update={(lanEnabled) => ({ lanEnabled })}
              />
              <ToggleRow
                title={t("autostartTitle")}
                description={t("autostartDescription")}
                checked={state.autostart}
                update={(autostart) => ({ autostart })}
              />
            </>
          )}
        </Card>

        {state.settings && (
          <Card>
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
          </Card>
        )}

        <InfoCard />
      </div>
    </>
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

/** The language applies on reload; the window comes back to this page. */
function LanguageRow() {
  const { state, actions } = useStore();
  const save = useAction(async (language: Lang | null) => {
    await actions.updateSettings({ language });
    location.reload();
  });
  const titleId = useId();

  return (
    <div>
      <Row titleId={titleId} title={t("languageLabel")}>
        <Select
          aria-labelledby={titleId}
          className="w-56 max-w-full"
          value={state.settings?.language ?? ""}
          disabled={!state.settings || save.busy}
          onChange={(event) => {
            const value = event.target.value;
            void save.run(isLang(value) ? value : null);
          }}
        >
          <option value="">{t("languageSystem", { language: languageName(resolveLanguage(null)) })}</option>
          {LANGUAGES.map(({ tag, name }) => (
            <option key={tag} value={tag} lang={tag}>
              {name}
            </option>
          ))}
        </Select>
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
  const versionId = useId();

  if (state.overviewLoad.status === "error") return <LoadError error={state.overviewLoad.error} />;
  const info = state.info;

  return (
    <Card className="divide-y divide-line">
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
      <Row titleId={versionId} title={t("versionTitle")}>
        {info ? (
          <span className="font-mono text-[13px] text-fg-muted tabular-nums select-all">{info.version}</span>
        ) : (
          <Skeleton className="h-4 w-12" />
        )}
      </Row>
    </Card>
  );
}
