// The field the data panel inserts `{{field}}` into: the last focused
// bindable input of the properties panel. Kept outside React state because
// clicking a field chip must not re-render or blur anything first.

export type FieldMode = "template" | "path";

interface FieldTarget {
  input: HTMLInputElement | HTMLTextAreaElement;
  /** `template` inserts `{{path}}` at the caret; `path` replaces the value with the bare path. */
  mode: FieldMode;
  apply: (value: string) => void;
}

let target: FieldTarget | null = null;

export function setFieldTarget(next: FieldTarget): void {
  target = next;
}

/** Inserts `path` into the last focused bindable input; `false` when there is none on screen. */
export function insertField(path: string): boolean {
  if (!target?.input.isConnected) return false;
  const { input, mode, apply } = target;
  let value: string;
  let caret: number;
  if (mode === "path") {
    value = path;
    caret = path.length;
  } else {
    const token = `{{${path}}}`;
    const start = input.selectionStart ?? input.value.length;
    const end = input.selectionEnd ?? start;
    value = input.value.slice(0, start) + token + input.value.slice(end);
    caret = start + token.length;
  }
  apply(value);
  input.focus();
  // After React rendered the new value, which moves the caret to the end.
  requestAnimationFrame(() => {
    input.setSelectionRange(caret, caret);
  });
  return true;
}
