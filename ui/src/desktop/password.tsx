// Admin password inputs shared by the first-run setup screen and the
// change-password dialog (server mode only).

import { adminPasswordLength, MIN_ADMIN_PASSWORD } from "../api";
import { t } from "../i18n/desktop";
import { Field, INPUT_CLASS } from "./ui";

export interface NewPasswordErrors {
  password: string | null;
  confirm: string | null;
}

/** Client-side check of a new admin password; the server enforces the same length. */
export function validateNewPassword(password: string, confirm: string): NewPasswordErrors {
  return {
    password:
      adminPasswordLength(password) >= MIN_ADMIN_PASSWORD ? null : t("passwordRule", { min: MIN_ADMIN_PASSWORD }),
    confirm: confirm === password ? null : t("validationPasswordMismatch"),
  };
}

export function PasswordInput({
  control,
  value,
  autoComplete,
  autoFocus = false,
  onChange,
}: {
  control: { id: string; "aria-describedby"?: string; "aria-invalid"?: true };
  value: string;
  autoComplete: "current-password" | "new-password";
  autoFocus?: boolean;
  onChange: (value: string) => void;
}) {
  return (
    <input
      {...control}
      type="password"
      className={INPUT_CLASS}
      value={value}
      autoComplete={autoComplete}
      autoFocus={autoFocus}
      onChange={(e) => {
        onChange(e.target.value);
      }}
    />
  );
}

/** New password + confirmation. `errors` is `null` until the form was submitted. */
export function NewPasswordFields({
  password,
  confirm,
  errors,
  onPassword,
  onConfirm,
}: {
  password: string;
  confirm: string;
  errors: NewPasswordErrors | null;
  onPassword: (value: string) => void;
  onConfirm: (value: string) => void;
}) {
  return (
    <>
      <Field
        label={t("passwordNew")}
        hint={t("passwordRule", { min: MIN_ADMIN_PASSWORD })}
        error={errors?.password ?? null}
      >
        {(control) => (
          <PasswordInput control={control} value={password} autoComplete="new-password" onChange={onPassword} />
        )}
      </Field>
      <Field label={t("passwordConfirm")} error={errors?.confirm ?? null}>
        {(control) => (
          <PasswordInput control={control} value={confirm} autoComplete="new-password" onChange={onConfirm} />
        )}
      </Field>
    </>
  );
}
