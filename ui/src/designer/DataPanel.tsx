// Left panel, "data" tab: the sample data JSON and its fields, which insert
// `{{field}}` into the last edited property.

import { Braces } from "lucide-react";
import { useId } from "react";

import { useToast } from "../desktop/toast";
import { Button } from "../desktop/ui";
import { t } from "../i18n/designer";
import { CONTROL_CLASS, SwitchRow } from "./controls";
import { insertField } from "./fields";
import { display, fieldPaths, lookup, sampleRecord, useDesigner } from "./state";

/** Characters of a value shown next to its field. */
const PREVIEW_CHARS = 24;

export function DataPanel() {
  const { state, dispatch } = useDesigner();
  const toast = useToast();
  const id = useId();
  const records = Array.isArray(state.sample) ? state.sample.length : null;
  const record = sampleRecord(state.sample);
  const paths = fieldPaths(record);
  // Arrays of objects (table rows) also list their items' fields, relative to the row.
  const lists = paths.flatMap((path) => {
    const value = lookup(record, path);
    if (!Array.isArray(value)) return [];
    const fields = fieldPaths(value[0]);
    return fields.length === 0 ? [] : [{ path, item: value[0] as unknown, fields }];
  });

  const pick = (path: string) => {
    if (insertField(path)) return;
    const token = `{{${path}}}`;
    navigator.clipboard.writeText(token).then(
      () => {
        toast(t("copiedField", { field: token }));
      },
      () => {
        toast(t("copyFailed"), "error");
      },
    );
  };

  const chip = (path: string, data: unknown, field = path) => {
    const value = lookup(data, path);
    const preview = Array.isArray(value) ? `[${String(value.length)}]` : display(value);
    return (
      <li key={field}>
        <button
          type="button"
          title={path}
          // Keep focus (and the caret) in the field being edited.
          onMouseDown={(event) => {
            event.preventDefault();
          }}
          onClick={() => {
            pick(path);
          }}
          className="focus-ring flex h-7 w-full cursor-default items-center gap-2 rounded-md px-2 text-left text-xs transition-colors duration-100 hover:bg-surface-2"
        >
          <Braces className="size-3.5 shrink-0 text-accent-text" strokeWidth={1.9} aria-hidden />
          <span className="truncate font-mono text-fg">{path}</span>
          {preview !== "" && (
            <span className="ml-auto max-w-[45%] shrink-0 truncate text-fg-subtle">
              {preview.length > PREVIEW_CHARS ? `${preview.slice(0, PREVIEW_CHARS)}…` : preview}
            </span>
          )}
        </button>
      </li>
    );
  };

  return (
    <div className="flex flex-col gap-4 p-4">
      <SwitchRow
        label={t("showData")}
        hint={t("showDataHint")}
        checked={state.showData}
        onChange={(show) => {
          dispatch({ type: "showData", show });
        }}
      />
      <div className="flex flex-col gap-1.5">
        <div className="flex items-center justify-between gap-2">
          <label htmlFor={id} className="text-xs font-medium text-fg-muted">
            {t("sampleData")}
          </label>
          <Button
            size="sm"
            variant="ghost"
            className="-mr-2 h-6"
            disabled={state.sampleError}
            onClick={() => {
              dispatch({ type: "setSample", text: JSON.stringify(state.sample, null, 2) });
            }}
          >
            {t("format")}
          </Button>
        </div>
        <textarea
          id={id}
          value={state.sampleText}
          spellCheck={false}
          rows={12}
          aria-invalid={state.sampleError || undefined}
          aria-describedby={`${id}-note`}
          onChange={(event) => {
            dispatch({ type: "setSample", text: event.target.value });
          }}
          className={`${CONTROL_CLASS} h-auto resize-y py-2 font-mono text-xs leading-[1.1rem]`}
        />
        <p id={`${id}-note`} className={`text-xs leading-4 ${state.sampleError ? "text-danger" : "text-fg-subtle"}`}>
          {state.sampleError
            ? t("sampleInvalid")
            : records === null
              ? t("sampleHint")
              : t("records", { count: records })}
        </p>
      </div>
      <section aria-labelledby={`${id}-fields`} className="flex flex-col gap-1.5">
        <h3 id={`${id}-fields`} className="text-xs font-medium text-fg-muted">
          {t("fields")}
        </h3>
        {paths.length === 0 ? (
          <p className="text-xs leading-4 text-fg-subtle">{t("noFields")}</p>
        ) : (
          <>
            <p className="text-xs leading-4 text-fg-subtle">{t("fieldsHint")}</p>
            <ul className="-mx-2 flex flex-col">{paths.map((path) => chip(path, record))}</ul>
          </>
        )}
      </section>
      {lists.map((list) => (
        <section key={list.path} aria-label={t("rowFields", { path: list.path })} className="flex flex-col gap-1.5">
          <h3 className="text-xs font-medium text-fg-muted">{t("rowFields", { path: list.path })}</h3>
          <ul className="-mx-2 flex flex-col">
            {list.fields.map((field) => chip(field, list.item, `${list.path}.${field}`))}
          </ul>
        </section>
      ))}
    </div>
  );
}
