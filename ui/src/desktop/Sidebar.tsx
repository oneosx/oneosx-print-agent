// Collapsible sidebar. Wide windows: expanded or icon rail, persisted in
// localStorage and toggled with Ctrl/Cmd+B. Narrow windows (< 768 px): always
// a rail in the layout; expanding opens it as an overlay that closes on
// navigation, Esc or an outside click.

import {
  CircleHelp,
  Info,
  LayoutDashboard,
  LayoutTemplate,
  ListOrdered,
  PanelLeftClose,
  PanelLeftOpen,
  Printer as PrinterIcon,
  ScrollText,
  Settings as SettingsIcon,
  ShieldCheck,
  type LucideIcon,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react";

import logoUrl from "../assets/logo.svg";
import { t, type DesktopMessageKey } from "../i18n/desktop";
import type { Page } from "./App";
import { serviceLabel, serviceTone } from "./status";
import { useStore } from "./store";
import { THEME_ICONS, THEME_OPTIONS, THEME_PREFERENCES, useThemePreference } from "./theme";
import { SegmentedControl, StatusDot } from "./ui";

const NAV: readonly { page: Page; label: DesktopMessageKey; icon: LucideIcon }[] = [
  { page: "overview", label: "navOverview", icon: LayoutDashboard },
  { page: "printers", label: "navPrinters", icon: PrinterIcon },
  { page: "jobs", label: "navJobs", icon: ListOrdered },
  { page: "templates", label: "navTemplates", icon: LayoutTemplate },
  { page: "access", label: "navAccess", icon: ShieldCheck },
  { page: "logs", label: "navLogs", icon: ScrollText },
  { page: "help", label: "navHelp", icon: CircleHelp },
  { page: "settings", label: "navSettings", icon: SettingsIcon },
  { page: "about", label: "navAbout", icon: Info },
];

const STORAGE_KEY = "oneosx.sidebar";
const narrowQuery = window.matchMedia("(max-width: 767px)");
const SHORTCUT = /Mac|iPhone|iPad/.test(navigator.userAgent) ? "⌘B" : "Ctrl+B";

function readExpanded(): boolean {
  try {
    return localStorage.getItem(STORAGE_KEY) !== "collapsed";
  } catch {
    return true;
  }
}

function writeExpanded(expanded: boolean): void {
  try {
    localStorage.setItem(STORAGE_KEY, expanded ? "expanded" : "collapsed");
  } catch {
    // Not persisted; still applies for this session.
  }
}

function subscribeNarrow(onChange: () => void): () => void {
  narrowQuery.addEventListener("change", onChange);
  return () => {
    narrowQuery.removeEventListener("change", onChange);
  };
}

/** Text shown only while expanded: never wraps, fades and clips while the width animates. */
function Fade({ shown, className = "", children }: { shown: boolean; className?: string; children: ReactNode }) {
  return (
    // Hide fast before the rail narrows; reveal once the width has mostly grown.
    <span
      className={`overflow-hidden whitespace-nowrap transition-opacity ${shown ? "opacity-100 delay-100 duration-150" : "opacity-0 duration-75"} ${className}`}
    >
      {children}
    </span>
  );
}

/**
 * Label beside a rail item, on hover or keyboard focus of the enclosing
 * `group/tip` (its parent). Fixed-positioned next to the parent, so the
 * scrolling menu (overflow clips both axes) cannot cut it off.
 */
function RailTooltip({ children }: { children: ReactNode }) {
  const ref = useRef<HTMLSpanElement>(null);

  useEffect(() => {
    const tip = ref.current;
    const anchor = tip?.parentElement;
    if (!tip || !anchor) return;
    const place = () => {
      const rect = anchor.getBoundingClientRect();
      tip.style.top = `${String(rect.top + rect.height / 2)}px`;
      tip.style.left = `${String(rect.right + 12)}px`;
    };
    anchor.addEventListener("pointerenter", place);
    anchor.addEventListener("focus", place);
    return () => {
      anchor.removeEventListener("pointerenter", place);
      anchor.removeEventListener("focus", place);
    };
  }, []);

  return (
    <span
      ref={ref}
      aria-hidden
      className="pointer-events-none fixed z-50 flex -translate-y-1/2 items-center gap-2 rounded-md bg-fg px-2 py-1 text-xs font-medium whitespace-nowrap text-canvas opacity-0 elevation-pop transition-opacity duration-150 group-hover/tip:opacity-100 group-focus-visible/tip:opacity-100"
    >
      {children}
    </span>
  );
}

export function Sidebar({ page, onNavigate }: { page: Page; onNavigate: (page: Page) => void }) {
  const { state } = useStore();
  const [theme, setTheme] = useThemePreference();
  const narrow = useSyncExternalStore(subscribeNarrow, () => narrowQuery.matches);
  const [persisted, setPersisted] = useState(readExpanded);
  const [overlay, setOverlay] = useState(false);
  const [wasNarrow, setWasNarrow] = useState(narrow);
  if (wasNarrow !== narrow) {
    // Crossing the breakpoint drops a temporary overlay; wide windows show the persisted state.
    setWasNarrow(narrow);
    setOverlay(false);
  }

  const expanded = narrow ? overlay : persisted;
  const toggle = useCallback(() => {
    if (narrowQuery.matches) {
      setOverlay((open) => !open);
    } else {
      setPersisted((open) => {
        writeExpanded(!open);
        return !open;
      });
    }
  }, []);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && !event.altKey && !event.shiftKey && event.key.toLowerCase() === "b") {
        event.preventDefault();
        if (!event.repeat) toggle();
      } else if (event.key === "Escape" && narrowQuery.matches) {
        setOverlay(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [toggle]);

  const pending = state.requests.length;
  const updateAvailable = state.update?.state === "available";
  const nextTheme =
    THEME_PREFERENCES[(THEME_PREFERENCES.indexOf(theme) + 1) % THEME_PREFERENCES.length] ?? "system";
  const ThemeIcon = THEME_ICONS[theme];
  const toggleLabel = expanded ? t("sidebarCollapse") : t("sidebarExpand");
  const overlaid = narrow && expanded;
  const width = expanded ? "w-60" : "w-16";

  return (
    <>
      {overlaid && (
        <div
          aria-hidden
          className="fixed inset-0 z-30 animate-fade-in bg-scrim"
          onClick={() => {
            setOverlay(false);
          }}
        />
      )}
      {/* In-flow placeholder; narrow windows keep the rail width and overlay the panel. */}
      <div className={`relative h-full shrink-0 transition-[width] duration-200 ease-out ${narrow ? "w-16" : width}`}>
        <aside
          className={`absolute inset-y-0 left-0 flex flex-col border-r border-line bg-sidebar transition-[width,box-shadow] duration-200 ease-out ${width} ${
            overlaid ? "z-40 elevation-dialog" : "z-20"
          }`}
        >
          <div className="group/brand relative flex h-16 shrink-0 items-center gap-3 px-4">
            <img
              src={logoUrl}
              alt=""
              draggable={false}
              className={`size-8 shrink-0 rounded-[9px] elevation-raised transition-opacity duration-150 select-none ${
                expanded ? "" : "group-hover/brand:opacity-0 group-has-focus-visible/brand:opacity-0"
              }`}
            />
            {/* pr-10 keeps long translated names clear of the collapse button. */}
            <Fade shown={expanded} className="min-w-0 pr-10 text-sm font-semibold tracking-[-0.01em] text-fg">
              <span className="block truncate" title={t("appName")}>
                {t("appName")}
              </span>
            </Fade>
            <button
              type="button"
              aria-label={toggleLabel}
              aria-expanded={expanded}
              onClick={toggle}
              className={`group/tip focus-ring absolute top-4 flex size-8 cursor-default items-center justify-center rounded-lg text-fg-muted transition-[opacity,background-color,color] duration-150 hover:bg-surface-3/70 hover:text-fg ${
                expanded
                  ? "left-[196px]"
                  : "left-4 opacity-0 group-hover/brand:opacity-100 focus-visible:opacity-100"
              }`}
            >
              {expanded ? (
                <PanelLeftClose className="size-4" strokeWidth={1.8} aria-hidden />
              ) : (
                <PanelLeftOpen className="size-4" strokeWidth={1.8} aria-hidden />
              )}
              <RailTooltip>
                {toggleLabel}
                <kbd className="font-sans text-[11px] opacity-60">{SHORTCUT}</kbd>
              </RailTooltip>
            </button>
          </div>

          {/* Brand header and footer stay fixed; only the menu scrolls when
              the window is too short for it. */}
          <nav
            aria-label={t("navLabel")}
            className="min-h-0 flex-1 overflow-x-hidden overflow-y-auto overscroll-contain px-3 pt-2"
          >
            <ul className="flex flex-col gap-0.5">
              {NAV.map(({ page: target, label, icon: Icon }) => {
                const active = target === page;
                const text = t(label);
                return (
                  <li key={target}>
                    <button
                      type="button"
                      aria-current={active ? "page" : undefined}
                      aria-label={expanded ? undefined : text}
                      onClick={() => {
                        onNavigate(target);
                        setOverlay(false);
                      }}
                      className={`group/tip focus-ring relative flex h-9 w-full cursor-default items-center gap-3 rounded-lg pr-2.5 pl-3 text-sm transition-colors duration-150 ${
                        active
                          ? "bg-surface font-medium text-fg elevation-raised dark:bg-surface-2"
                          : "text-fg-muted hover:bg-surface-3/60 hover:text-fg"
                      }`}
                    >
                      <Icon
                        className={`size-4 shrink-0 ${active ? "text-accent-text" : ""}`}
                        strokeWidth={active ? 2.1 : 1.8}
                        aria-hidden
                      />
                      <Fade shown={expanded} className="min-w-0 flex-1 text-left">
                        {text}
                      </Fade>
                      {target === "access" && pending > 0 && expanded && (
                        <span className="min-w-5 rounded-full bg-warning-solid px-1.5 text-center text-[11px] leading-5 font-semibold text-[#2a1a00] tabular-nums">
                          {pending}
                        </span>
                      )}
                      {target === "access" && pending > 0 && !expanded && (
                        <span
                          aria-hidden
                          className="absolute top-1.5 left-[34px] size-2 rounded-full bg-warning-solid ring-2 ring-sidebar"
                        />
                      )}
                      {target === "about" && updateAvailable && (
                        <>
                          <span
                            aria-hidden
                            className={`rounded-full bg-accent ring-2 ring-sidebar ${
                              expanded ? "mr-1 size-1.5" : "absolute top-1.5 left-[34px] size-2"
                            }`}
                          />
                          <span className="sr-only">{t("updateBadge")}</span>
                        </>
                      )}
                      {!expanded && <RailTooltip>{text}</RailTooltip>}
                    </button>
                  </li>
                );
              })}
            </ul>
          </nav>

          <div className="flex shrink-0 flex-col gap-3 border-t border-line py-4">
            <div
              role="status"
              className="group/tip focus-ring relative flex h-5 items-center gap-2 rounded-sm pr-4 pl-7 text-xs text-fg-muted"
              tabIndex={expanded ? undefined : 0}
              aria-label={expanded ? undefined : serviceLabel(state.service)}
            >
              <StatusDot tone={serviceTone(state.service)} pulse={state.service?.state === "running"} />
              <Fade shown={expanded} className="min-w-0 flex-1">
                {serviceLabel(state.service)}
              </Fade>
              {state.info && (
                <Fade shown={expanded} className="font-mono text-[11px] text-fg-subtle tabular-nums">
                  v{state.info.version}
                </Fade>
              )}
              {!expanded && <RailTooltip>{serviceLabel(state.service)}</RailTooltip>}
            </div>
            {expanded ? (
              <div className="overflow-hidden px-4">
                <SegmentedControl
                  label={t("themeLabel")}
                  value={theme}
                  options={THEME_OPTIONS}
                  onChange={setTheme}
                  compact
                />
              </div>
            ) : (
              <div className="px-4">
                <button
                  type="button"
                  aria-label={t("themeCycle", { theme: t(`theme.${theme}`) })}
                  onClick={() => {
                    setTheme(nextTheme);
                  }}
                  className="group/tip focus-ring relative flex size-8 cursor-default items-center justify-center rounded-lg text-fg-muted transition-colors duration-150 hover:bg-surface-3/60 hover:text-fg"
                >
                  <ThemeIcon className="size-4" aria-hidden />
                  <RailTooltip>{t("themeCycle", { theme: t(`theme.${theme}`) })}</RailTooltip>
                </button>
              </div>
            )}
          </div>
        </aside>
      </div>
    </>
  );
}
