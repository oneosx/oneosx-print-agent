// The app's identity: name, version, and links to the project. Links open in
// the system browser on the desktop (the window never navigates away) and in a
// new tab in server mode.

import { openUrl } from "@tauri-apps/plugin-opener";
import { ArrowUpRight, Bug, CodeXml, Globe, Scale, type LucideIcon } from "lucide-react";
import type { MouseEvent } from "react";

import { serverMode } from "../api";
import logoUrl from "../assets/logo.svg";
import { t, type DesktopMessageKey } from "../i18n/desktop";
import { useStore } from "./store";
import { useToast } from "./toast";
import { Card, Skeleton } from "./ui";

const REPOSITORY = "https://github.com/oneosx/oneosx-print-agent";

// The desktop capability (`src-tauri/capabilities/default.json`) only lets
// these hosts open: keep the two in sync.
const LINKS: readonly { label: DesktopMessageKey; value: string; href: string; icon: LucideIcon }[] = [
  { label: "aboutWebsite", value: "oneosx.com", href: "https://oneosx.com", icon: Globe },
  { label: "aboutSource", value: "GitHub", href: REPOSITORY, icon: CodeXml },
  { label: "aboutIssues", value: "GitHub Issues", href: `${REPOSITORY}/issues`, icon: Bug },
  { label: "aboutLicense", value: "MIT", href: `${REPOSITORY}/blob/main/LICENSE`, icon: Scale },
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
        <p className="mt-1.5 h-5 text-[13px] leading-5 text-fg-subtle tabular-nums">
          {state.info ? (
            `${t("versionTitle")} ${state.info.version}`
          ) : (
            state.overviewLoad.status !== "error" && <Skeleton className="mt-0.5 h-4 w-20" />
          )}
        </p>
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
