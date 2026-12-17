// The template designer page: toolbar, layers/data panel, canvas and
// properties. The draft autosaves locally; design requests from web pages
// take over the page until they are answered.

import { PanelLeftClose, PanelLeftOpen, PanelRightOpen } from "lucide-react";
import { useCallback, useEffect, useId, useMemo, useReducer, useRef, useState, type KeyboardEvent } from "react";

import { saveTextFile, toIpcError } from "../api";
import { useToast } from "../desktop/toast";
import { Button, ConfirmDialog, Dialog } from "../desktop/ui";
import { errorText } from "../i18n/errors";
import { t } from "../i18n/designer";
import { DesignerCanvas, type CanvasHandle } from "./canvas";
import { CONTROL_CLASS, IconButton } from "./controls";
import { DataPanel } from "./DataPanel";
import { MAX_TEMPLATE_FILE_BYTES, parseTemplate, sdkSnippet, templateFileName, templateJson } from "./io";
import { LayersPanel } from "./LayersPanel";
import { paletteElement, type PaletteItem } from "./palette";
import { JobDialog } from "./PreviewDialog";
import { PropertiesPanel } from "./PropertiesPanel";
import { SessionAsk, SessionBanner, useDesignSession } from "./session";
import {
  DesignerContext,
  designerReducer,
  initialState,
  loadDraft,
  saveDraft,
  type DesignerAction,
  type DesignerState,
} from "./state";
import { Toolbar, type FileActions } from "./Toolbar";

/** Autosave runs this long after the last change. */
const AUTOSAVE_MS = 500;

/** Which side panels are open; kept across sessions. */
const PANELS_KEY = "oneosx.designer.panels";

interface Panels {
  left: boolean;
  right: boolean;
}

function loadPanels(): Panels {
  try {
    const stored = JSON.parse(localStorage.getItem(PANELS_KEY) ?? "{}") as Partial<Panels> | null;
    return { left: stored?.left !== false, right: stored?.right !== false };
  } catch {
    return { left: true, right: true };
  }
}

function savePanels(panels: Panels): void {
  try {
    localStorage.setItem(PANELS_KEY, JSON.stringify(panels));
  } catch {
    // Not persisted; applies for this session.
  }
}

function restoreDraft(): DesignerState {
  const draft = loadDraft();
  const state = initialState();
  return draft
    ? designerReducer(state, { type: "load", template: draft.template, sampleText: draft.sampleText, dirty: draft.dirty })
    : state;
}

type Tab = "layers" | "data";

export default function DesignerPage() {
  const [state, dispatch] = useReducer(designerReducer, undefined, restoreDraft);
  const context = useMemo(() => ({ state, dispatch }), [state]);
  const toast = useToast();
  const canvas = useRef<CanvasHandle>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const [tab, setTab] = useState<Tab>("layers");
  const [panels, setPanels] = useState<Panels>(loadPanels);
  const setPanel = (side: keyof Panels, open: boolean) => {
    const next = { ...panels, [side]: open };
    setPanels(next);
    savePanels(next);
  };
  const [job, setJob] = useState<"preview" | "print" | null>(null);
  /** Waits for "discard changes" before replacing the template. */
  const [discard, setDiscard] = useState<(() => void) | null>(null);
  const [importing, setImporting] = useState(false);
  const session = useDesignSession(state, dispatch);
  const sessionOpen = session.session !== null;

  // Draft autosave; a design request's template is not the draft.
  useEffect(() => {
    if (sessionOpen) return;
    const timer = window.setTimeout(() => {
      saveDraft({ template: state.template, sampleText: state.sampleText, dirty: state.dirty });
    }, AUTOSAVE_MS);
    return () => {
      window.clearTimeout(timer);
    };
  }, [state.template, state.sampleText, state.dirty, sessionOpen]);

  /** Runs `replace` now, or after confirming when unsaved work would be lost. */
  const guard = (replace: () => void) => {
    if (state.dirty) setDiscard(() => replace);
    else replace();
  };

  const load = useCallback(
    (action: Extract<DesignerAction, { type: "load" }>) => {
      dispatch(action);
      setTab("layers");
    },
    [dispatch],
  );

  const copy = (text: string, done: string) => {
    navigator.clipboard.writeText(text).then(
      () => {
        toast(done);
      },
      () => {
        toast(t("copyFailed"), "error");
      },
    );
  };

  const file: FileActions = {
    newTemplate: () => {
      guard(() => {
        const { widthMm, heightMm } = state.template.page;
        load({ type: "load", template: { version: 1, page: { widthMm, heightMm }, elements: [] } });
      });
    },
    open: () => {
      guard(() => {
        fileInput.current?.click();
      });
    },
    importJson: () => {
      guard(() => {
        setImporting(true);
      });
    },
    exportFile: () => {
      saveTextFile(templateFileName(state.template, t("untitled")), templateJson(state.template)).then(
        (saved) => {
          if (!saved) return;
          dispatch({ type: "markSaved" });
          toast(t("exported"));
        },
        (reason: unknown) => {
          const error = toIpcError(reason);
          toast(errorText(error.code, error.message), "error");
        },
      );
    },
    copyJson: () => {
      navigator.clipboard.writeText(templateJson(state.template)).then(
        () => {
          dispatch({ type: "markSaved" });
          toast(t("copiedJson"));
        },
        () => {
          toast(t("copyFailed"), "error");
        },
      );
    },
    copySdk: () => {
      copy(sdkSnippet(state.template, state.sampleError ? undefined : state.sample), t("copiedSdk"));
    },
  };

  /** Loads a parsed file; a template without data keeps the current sample data. */
  const open = (text: string): string | null => {
    const parsed = parseTemplate(text);
    if (!parsed.ok) return t(parsed.error);
    load(
      parsed.data === undefined
        ? { type: "load", template: parsed.template, sampleText: state.sampleText }
        : { type: "load", template: parsed.template, sample: parsed.data },
    );
    return null;
  };

  const add = (item: PaletteItem) => {
    const center = canvas.current?.centerMm() ?? {
      xMm: state.template.page.widthMm / 2,
      yMm: (state.template.page.heightMm ?? 40) / 2,
    };
    dispatch({ type: "add", element: paletteElement(state.template, item, center.xMm, center.yMm) });
  };

  return (
    <DesignerContext value={context}>
      <div className="flex min-h-0 min-w-0 flex-1 flex-col bg-canvas" aria-label={t("pageLabel")} role="region">
        <SessionBanner controls={session} />
        <Toolbar
          file={file}
          onAdd={add}
          onPreview={() => {
            setJob("preview");
          }}
          onPrint={() => {
            setJob("print");
          }}
        />
        <div className="flex min-h-0 flex-1">
          {panels.left ? (
            <aside className="flex w-60 shrink-0 flex-col border-r border-line bg-surface">
              <Tabs
                tab={tab}
                onChange={setTab}
                onCollapse={() => {
                  setPanel("left", false);
                }}
              />
              <div
                id={`designer-panel-${tab}`}
                role="tabpanel"
                aria-labelledby={`designer-tab-${tab}`}
                className="min-h-0 flex-1 overflow-y-auto overscroll-contain"
              >
                {tab === "layers" ? (
                  <LayersPanel
                    onPointerSelect={() => {
                      canvas.current?.focus();
                    }}
                  />
                ) : (
                  <DataPanel />
                )}
              </div>
            </aside>
          ) : (
            <aside className="flex w-9 shrink-0 flex-col items-center border-r border-line bg-surface py-2">
              <IconButton
                icon={PanelLeftOpen}
                label={t("expandLeft")}
                onClick={() => {
                  setPanel("left", true);
                }}
              />
            </aside>
          )}
          <div className="flex min-h-0 min-w-0 flex-1 flex-col">
            <DesignerCanvas ref={canvas} />
          </div>
          {panels.right ? (
            <aside
              aria-label={t("properties")}
              className="w-72 shrink-0 overflow-y-auto overscroll-contain border-l border-line bg-surface"
            >
              <PropertiesPanel
                onCollapse={() => {
                  setPanel("right", false);
                }}
              />
            </aside>
          ) : (
            <aside className="flex w-9 shrink-0 flex-col items-center border-l border-line bg-surface py-2">
              <IconButton
                icon={PanelRightOpen}
                label={t("expandRight")}
                onClick={() => {
                  setPanel("right", true);
                }}
              />
            </aside>
          )}
        </div>
      </div>
      <input
        ref={fileInput}
        type="file"
        accept=".json,application/json"
        className="hidden"
        tabIndex={-1}
        onChange={(event) => {
          const picked = event.target.files?.[0];
          event.target.value = "";
          if (!picked) return;
          if (picked.size > MAX_TEMPLATE_FILE_BYTES) {
            toast(t("fileTooLarge"), "error");
            return;
          }
          picked.text().then(
            (text) => {
              const error = open(text);
              if (error) toast(error, "error");
            },
            () => {
              toast(t("readFailed"), "error");
            },
          );
        }}
      />
      <ImportDialog
        open={importing}
        onClose={() => {
          setImporting(false);
        }}
        onImport={open}
      />
      <ConfirmDialog
        open={discard !== null}
        title={t("discardTitle")}
        message={t("discardText")}
        confirmLabel={t("discard")}
        onConfirm={() => {
          discard?.();
          return Promise.resolve();
        }}
        onClose={() => {
          setDiscard(null);
        }}
      />
      <JobDialog
        mode={job}
        onClose={() => {
          setJob(null);
        }}
      />
      <SessionAsk controls={session} />
    </DesignerContext>
  );
}

const TABS: readonly Tab[] = ["layers", "data"];

function Tabs({ tab, onChange, onCollapse }: { tab: Tab; onChange: (tab: Tab) => void; onCollapse: () => void }) {
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
    event.preventDefault();
    const next = tab === "layers" ? "data" : "layers";
    onChange(next);
    document.getElementById(`designer-tab-${next}`)?.focus();
  };
  return (
    <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line pr-2 pl-4">
      <div role="tablist" onKeyDown={onKeyDown} className="flex h-full flex-1 items-end gap-4">
        {TABS.map((value) => {
          const selected = value === tab;
          return (
            <button
              key={value}
              id={`designer-tab-${value}`}
              type="button"
              role="tab"
              aria-selected={selected}
              aria-controls={`designer-panel-${value}`}
              tabIndex={selected ? 0 : -1}
              onClick={() => {
                onChange(value);
              }}
              className={`focus-ring -mb-px flex h-11 cursor-default items-center border-b-2 text-[13px] font-medium transition-colors duration-150 ${
                selected ? "border-accent text-fg" : "border-transparent text-fg-muted hover:text-fg"
              }`}
            >
              {value === "layers" ? t("tabLayers") : t("tabData")}
            </button>
          );
        })}
      </div>
      <IconButton icon={PanelLeftClose} label={t("collapseLeft")} onClick={onCollapse} />
    </div>
  );
}

function ImportDialog({
  open,
  onClose,
  onImport,
}: {
  open: boolean;
  onClose: () => void;
  /** Returns the error to show, or `null` once imported. */
  onImport: (text: string) => string | null;
}) {
  const id = useId();
  const [text, setText] = useState("");
  const [error, setError] = useState<string | null>(null);
  const close = () => {
    setText("");
    setError(null);
    onClose();
  };
  return (
    <Dialog
      open={open}
      onClose={close}
      title={t("importTitle")}
      description={t("importText")}
      size="lg"
      footer={
        <>
          <Button onClick={close}>{t("cancel")}</Button>
          <Button
            variant="primary"
            disabled={text.trim() === ""}
            onClick={() => {
              const failed = onImport(text);
              if (failed) setError(failed);
              else close();
            }}
          >
            {t("importAction")}
          </Button>
        </>
      }
    >
      <textarea
        id={id}
        aria-label={t("importTitle")}
        value={text}
        rows={14}
        spellCheck={false}
        aria-invalid={error !== null || undefined}
        aria-describedby={error ? `${id}-error` : undefined}
        onChange={(event) => {
          setText(event.target.value);
          setError(null);
        }}
        className={`${CONTROL_CLASS} h-auto resize-y py-2 font-mono text-xs leading-[1.1rem]`}
      />
      {error && (
        <p id={`${id}-error`} role="alert" className="mt-2 text-sm text-danger">
          {error}
        </p>
      )}
    </Dialog>
  );
}
