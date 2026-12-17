// The app's identity: name, version (with the update check), and links to the
// project. Links open in the system browser on the desktop (the window never
// navigates away) and in a new tab in server mode.

import { openUrl } from "@tauri-apps/plugin-opener";
import {
  ArrowUpRight,
  Bug,
  Check,
  CodeXml,
  Globe,
  LoaderCircle,
  RefreshCw,
  RotateCw,
  Scale,
  type LucideIcon,
} from "lucide-react";
import { useState, type MouseEvent } from "react";

import { serverMode } from "../api";
import logoUrl from "../assets/logo.svg";
import { t, type DesktopMessageKey } from "../i18n/desktop";
import { useAction } from "./hooks";
import { useStore } from "./store";
import { useToast } from "./toast";
import { Card, Skeleton } from "./ui";

type OpenLink = (event: MouseEvent<HTMLAnchorElement>) => void;

const REPOSITORY = "https://github.com/oneosx/oneosx-print-agent";

// The desktop capability (`src-tauri/capabilities/default.json`) only lets
// these hosts open: keep the two in sync.
const LINKS: readonly { label: DesktopMessageKey; value: string; href: string; icon: LucideIcon }[] = [
  { label: "aboutWebsite", value: "oneosx.com", href: "https://oneosx.com", icon: Globe },
  { label: "aboutSource", value: "GitHub", href: REPOSITORY, icon: CodeXml },
  { label: "aboutIssues", value: "GitHub Issues", href: `${REPOSITORY}/issues`, icon: Bug },
  { label: "aboutLicense", value: "Apache-2.0", href: `${REPOSITORY}/blob/main/LICENSE`, icon: Scale },
];

export function AboutPage() {
  const { state } = useStore();
  const notify = useToast();

  // Desktop: hand the URL to the system browser instead of following the link.
  const openExternally = (event: MouseEvent<HTMLAnchorElement>) => {
    if (serverMode || event.button > 1) return;
    event.preventDefault();
    openUrl(event.currentTarget.href).catch((reason: unknown) => {
      console.warn("cannot open link", reason);
      notify(t("openLinkFailed"), "error");
    });
  };

  return (
    <div className="flex flex-1 flex-col items-center">
      <div className="my-auto flex w-full max-w-md flex-col items-center pt-6">
        <img
          src={logoUrl}
          alt=""
          draggable={false}
          className="size-16 rounded-[18px] elevation-raised select-none"
        />
        <h1 className="mt-5 text-[22px] leading-7 font-semibold tracking-[-0.01em] text-fg">{t("appName")}</h1>
        <div className="mt-1.5 flex h-6 items-center gap-2.5 text-[13px] leading-5 text-fg-subtle tabular-nums">
          {state.info ? (
            <>
              <span>{`${t("versionTitle")} ${state.info.version}`}</span>
              <UpdateControl openLink={openExternally} />
            </>
          ) : (
            state.overviewLoad.status !== "error" && <Skeleton className="h-4 w-20" />
          )}
        </div>
        <p className="mt-3 text-center text-sm leading-5 text-pretty text-fg-muted">{t("aboutTagline")}</p>

        <Card className="mt-8 w-full overflow-hidden">
          <ul className="divide-y divide-line">
            {LINKS.map(({ label, value, href, icon: Icon }) => (
              <li key={href}>
                <a
                  href={href}
                  target="_blank"
                  rel="noopener noreferrer"
                  onClick={openExternally}
                  onAuxClick={openExternally}
                  className="group flex h-12 cursor-default items-center gap-3 px-4 text-sm transition-colors duration-150 hover:bg-surface-2/70 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring"
                >
                  <span className="flex size-7 shrink-0 items-center justify-center rounded-md bg-surface-2 text-fg-muted ring-1 ring-line ring-inset dark:bg-surface-3">
                    <Icon className="size-3.5" strokeWidth={1.9} aria-hidden />
                  </span>
                  <span className="min-w-0 flex-1 truncate font-medium text-fg">
                    {t(label)}
                    <span className="sr-only">{t("aboutOpensInBrowser")}</span>
                  </span>
                  <span className="truncate text-[13px] text-fg-subtle">{value}</span>
                  <ArrowUpRight
                    className="size-3.5 shrink-0 text-fg-subtle transition-transform duration-150 group-hover:translate-x-px group-hover:-translate-y-px"
                    aria-hidden
                  />
                </a>
              </li>
            ))}
          </ul>
        </Card>
      </div>

      <p className="pt-10 text-xs text-fg-subtle">© 2026 oneosx</p>
    </div>
  );
}

/**
 * A newer version: a link to its release page. Otherwise a button that
 * checks now and shows the last outcome. Updating is up to the user.
 */
function UpdateControl({ openLink }: { openLink: OpenLink }) {
  const { state, actions } = useStore();
  const check = useAction(actions.checkUpdates);
  // Offline and intranet machines fail every daily check; only a check the
  // user asked for reports it.
  const [asked, setAsked] = useState(false);
  const update = state.update;

  if (update?.state === "available") {
    return (
      <a
        href={update.url}
        target="_blank"
        rel="noopener noreferrer"
        onClick={openLink}
        onAuxClick={openLink}
        className="group inline-flex h-6 cursor-default items-center gap-1.5 rounded-full bg-accent-soft pr-2 pl-2.5 text-xs font-medium text-accent-text ring-1 ring-accent-line ring-inset transition-colors duration-150 hover:bg-accent-soft/70 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
      >
        <span className="size-1.5 rounded-full bg-accent" aria-hidden />
        {t("updateAvailable", { version: update.version })}
        <ArrowUpRight
          className="size-3 transition-transform duration-150 group-hover:translate-x-px group-hover:-translate-y-px"
          aria-hidden
        />
        <span className="sr-only">{t("aboutOpensInBrowser")}</span>
      </a>
    );
  }

  const failure = asked && update?.state === "failed" ? update.message : null;
  const failed = failure !== null;
  const latest = update?.state === "upToDate";
  const [Icon, label] = check.busy
    ? [LoaderCircle, t("updateChecking")]
    : failed
      ? [RotateCw, t("updateFailed")]
      : latest
        ? [Check, t("updateLatest")]
        : [RefreshCw, t("updateCheck")];
  return (
    <button
      type="button"
      onClick={() => {
        setAsked(true);
        void check.run();
      }}
      disabled={check.busy}
      // Hovering the outcome tells what a click does (or why it failed).
      title={failure ?? (latest ? t("updateCheck") : undefined)}
      aria-live="polite"
      className={`inline-flex h-6 cursor-default items-center gap-1.5 rounded-full px-2.5 text-xs ring-1 ring-inset transition-colors duration-150 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring disabled:opacity-80 ${
        check.busy
          ? "text-fg-muted ring-line"
          : failed
            ? "text-warning ring-warning-line hover:bg-warning-soft"
            : latest
              ? "text-success ring-success-line hover:bg-success-soft"
              : "text-fg-muted ring-line hover:bg-surface-2 hover:text-fg"
      }`}
    >
      <Icon className={`size-3 ${check.busy ? "animate-spin" : ""}`} strokeWidth={2.2} aria-hidden />
      {label}
    </button>
  );
}
