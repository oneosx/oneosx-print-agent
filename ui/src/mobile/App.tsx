import type { PrintAgentError } from "@oneosx/print-agent";
import { CircleAlert, LoaderCircle, RotateCw, WifiOff } from "lucide-react";
import { use, useCallback, useState, type ReactNode } from "react";

import { t } from "../i18n/mobile";
import { PrintScreen } from "./PrintScreen";
import { connectStored, errorMessage, forgetPairing, type Session } from "./session";
import { buttonPrimary, buttonSecondary } from "./styles";
import { Banner, BrandMark, LanguageControl, ThemeControl } from "./ui";

export function App({ initial }: { initial: Promise<Session> }) {
  const first = use(initial);
  const [override, setOverride] = useState<Session | null>(null);
  const [retrying, setRetrying] = useState(false);
  const session = override ?? first;

  const retry = useCallback(() => {
    setRetrying(true);
    void connectStored().then((next) => {
      setOverride(next);
      setRetrying(false);
    });
  }, []);

  /** `error`: why the agent stopped accepting this phone; absent when the user unpaired. */
  const signOut = useCallback((error?: PrintAgentError) => {
    forgetPairing();
    setOverride(error ? { state: "unpaired", error, canResume: false } : { state: "unpaired", canResume: false });
  }, []);

  switch (session.state) {
    case "ready":
      return <PrintScreen agent={session.agent} deviceName={session.deviceName} onSignOut={signOut} />;
    case "unpaired":
      return (
        <Screen footer={<ScreenControls />}>
          <BrandMark size="lg" />
          <h1 className="mt-5 text-[22px] font-semibold tracking-tight">{t("pairTitle")}</h1>
          {session.error && (
            <div className="mt-5 w-full text-left">
              <Banner tone="danger">
                {session.error.code === "unauthorized"
                  ? t("pairRevoked")
                  : session.error.code === "bad_request"
                    ? t("pairInvalid")
                    : t("pairFailed", { error: errorMessage(session.error) })}
              </Banner>
            </div>
          )}
          <ol className="mt-6 w-full divide-y divide-line overflow-hidden rounded-2xl border border-line bg-surface text-left shadow-card">
            {(["pairStep1", "pairStep2", "pairStep3"] as const).map((key, index) => (
              <li key={key} className="flex items-center gap-3.5 px-4 py-3.5">
                <span className="inline-flex size-7 shrink-0 items-center justify-center rounded-full bg-accent/10 text-sm font-semibold text-accent-fg tabular-nums">
                  {index + 1}
                </span>
                <span className="text-[15px] leading-snug text-fg">{t(key)}</span>
              </li>
            ))}
          </ol>
          {session.canResume && (
            <button type="button" className={`${buttonSecondary} mt-4 w-full`} disabled={retrying} onClick={retry}>
              {retrying && <LoaderCircle aria-hidden className="size-[18px] animate-spin" />}
              {t("resumePairing")}
            </button>
          )}
        </Screen>
      );
    case "failed":
      return (
        <Screen footer={<ScreenControls />}>
          <span className="inline-flex size-16 items-center justify-center rounded-[20px] bg-danger-dot/10 text-danger ring-1 ring-danger-dot/20">
            {OFFLINE_CODES[session.error.code] ? (
              <WifiOff aria-hidden className="size-8" strokeWidth={1.75} />
            ) : (
              <CircleAlert aria-hidden className="size-8" strokeWidth={1.75} />
            )}
          </span>
          <h1 className="mt-5 text-[22px] font-semibold tracking-tight">{t("connectFailedTitle")}</h1>
          <p className="mt-2 max-w-xs text-[15px] leading-relaxed text-fg-muted">
            {session.error.code === "agent_not_found" ? t("connectFailedHint") : errorMessage(session.error)}
          </p>
          <button type="button" className={`${buttonPrimary} mt-7 w-full`} disabled={retrying} onClick={retry}>
            {retrying ? (
              <LoaderCircle aria-hidden className="size-5 animate-spin" />
            ) : (
              <RotateCw aria-hidden className="size-5" />
            )}
            {t("retry")}
          </button>
        </Screen>
      );
  }
}

/** Errors meaning the agent (or its relay) is out of reach rather than refusing this phone. */
const OFFLINE_CODES: Partial<Record<string, true>> = {
  agent_not_found: true,
  network_error: true,
  relay_offline: true,
  relay_timeout: true,
};

export function Loading({ pairing }: { pairing: boolean }) {
  return (
    <Screen>
      <BrandMark size="lg" />
      <p role="status" className="mt-6 flex items-center gap-2 text-[15px] text-fg-muted">
        <LoaderCircle aria-hidden className="size-4 animate-spin" />
        {pairing ? t("pairingNow") : t("loading")}
      </p>
    </Screen>
  );
}

/** Theme and language, under the screens before the print screen. */
function ScreenControls() {
  return (
    <div className="flex flex-col gap-2">
      <ThemeControl />
      <LanguageControl />
    </div>
  );
}

/** Full-height centered layout for the states before the print screen. */
function Screen({ children, footer }: { children: ReactNode; footer?: ReactNode }) {
  return (
    <div className="mx-auto flex min-h-dvh max-w-sm flex-col px-6 pt-[max(2rem,env(safe-area-inset-top))] pb-[max(1.5rem,env(safe-area-inset-bottom))]">
      <main className="flex flex-1 flex-col items-center justify-center text-center motion-safe:animate-fade-in">
        {children}
      </main>
      {footer && <div className="mt-8">{footer}</div>}
    </div>
  );
}
