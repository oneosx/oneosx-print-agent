// Server mode only: the admin page's login screen, or the first-run setup
// (setup code from the server log + new password). Success reloads the page,
// which then opens the app in the agent's configured language.

import { useId, useState, type SubmitEvent } from "react";

import { getAdminSession, login, setupAdmin, type IpcError } from "../api";
import logoUrl from "../assets/logo.svg";
import { getStoredLanguage, isLang, LANGUAGES, languageName, resolveLanguage, setStoredLanguage } from "../i18n";
import { t } from "../i18n/desktop";
import { useAction } from "./hooks";
import { NewPasswordFields, PasswordInput, validateNewPassword } from "./password";
import { THEME_OPTIONS, useThemePreference } from "./theme";
import { Button, Card, ErrorMessage, Field, INPUT_CLASS, SegmentedControl, Select } from "./ui";

const SETUP_CODE = /^\d{8}$/;
const RESET_COMMAND = "oneosx-print-server reset-password";

export function AuthScreen({ setupRequired, error }: { setupRequired: boolean; error: IpcError | null }) {
  const [setup, setSetup] = useState(setupRequired);

  return (
    <div className="h-full overflow-y-auto">
      <div className="mx-auto flex min-h-full w-full max-w-[23rem] flex-col justify-center px-5 py-10">
        <header className="mb-6 flex flex-col items-center text-center">
          <img
            src={logoUrl}
            alt=""
            draggable={false}
            className="mb-4 size-11 rounded-[12px] elevation-raised select-none"
          />
          <h1 className="text-[22px] leading-7 font-semibold tracking-[-0.01em] text-fg">{t("appName")}</h1>
          <p className="mt-1 text-sm leading-5 text-fg-muted">
            {setup ? t("authSetupDescription") : t("authLoginDescription")}
          </p>
        </header>

        <Card className="p-6">
          {error && <ErrorMessage error={error} detail className="mb-4" />}
          {setup ? (
            <SetupForm
              onSetupDone={() => {
                setSetup(false);
              }}
            />
          ) : (
            <LoginForm />
          )}
        </Card>

        {!setup && <ForgotHint />}

        <footer className="mt-8 flex flex-wrap items-center justify-center gap-3">
          <LanguageSelect />
          <ThemeSelect />
        </footer>
      </div>
    </div>
  );
}

function LoginForm() {
  const [password, setPassword] = useState("");
  const submit = useAction(async () => {
    await login(password);
    location.reload();
  });

  const onSubmit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    // Nothing to check yet; the field keeps focus.
    if (password) void submit.run();
  };

  return (
    <form noValidate onSubmit={onSubmit} className="flex flex-col gap-3">
      <Field label={t("authPassword")}>
        {(control) => (
          <PasswordInput
            control={control}
            value={password}
            autoComplete="current-password"
            autoFocus
            onChange={setPassword}
          />
        )}
      </Field>
      <ErrorMessage error={submit.error} />
      <Button type="submit" variant="primary" busy={submit.busy} className="mt-1 w-full">
        {t("authLogin")}
      </Button>
    </form>
  );
}

function SetupForm({ onSetupDone }: { onSetupDone: () => void }) {
  const [code, setCode] = useState("");
  const [password, setPassword] = useState("");
  const [confirm, setConfirm] = useState("");
  const [submitted, setSubmitted] = useState(false);
  const submit = useAction(async () => {
    try {
      await setupAdmin(code.trim(), password);
    } catch (reason) {
      // Someone else finished the setup meanwhile: log in instead.
      const done = await getAdminSession().then(
        (session) => !session.setupRequired,
        () => false,
      );
      if (done) onSetupDone();
      throw reason;
    }
    location.reload();
  });

  const errors = {
    code: SETUP_CODE.test(code.trim()) ? null : t("validationSetupCode"),
    ...validateNewPassword(password, confirm),
  };
  const valid = !errors.code && !errors.password && !errors.confirm;
  const onSubmit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    setSubmitted(true);
    if (valid) void submit.run();
  };

  return (
    <form noValidate onSubmit={onSubmit} className="flex flex-col gap-3">
      <Field label={t("authSetupCode")} hint={t("authSetupCodeHint")} error={submitted ? errors.code : null}>
        {(control) => (
          <input
            {...control}
            className={`${INPUT_CLASS} font-mono tracking-[0.2em] tabular-nums`}
            value={code}
            inputMode="numeric"
            maxLength={8}
            autoComplete="one-time-code"
            autoFocus
            onChange={(e) => {
              setCode(e.target.value.replace(/\D/g, ""));
            }}
          />
        )}
      </Field>
      <NewPasswordFields
        password={password}
        confirm={confirm}
        errors={submitted ? errors : null}
        onPassword={setPassword}
        onConfirm={setConfirm}
      />
      <ErrorMessage error={submit.error} />
      <Button type="submit" variant="primary" busy={submit.busy} className="mt-1 w-full">
        {t("authSetup")}
      </Button>
    </form>
  );
}

function ForgotHint() {
  const [before = "", after = ""] = t("authForgot", { command: "\u0000" }).split("\u0000");
  return (
    <p className="mt-4 px-2 text-center text-xs leading-5 text-balance text-fg-subtle">
      {before}
      <code className="rounded bg-surface-2 px-1 py-0.5 font-mono text-[11px] whitespace-nowrap text-fg-muted">
        {RESET_COMMAND}
      </code>
      {after}
    </p>
  );
}

/** Signed out, the language follows this browser (same preference as the phone page). */
function LanguageSelect() {
  const id = useId();
  return (
    <>
      <label htmlFor={id} className="sr-only">
        {t("languageLabel")}
      </label>
      <Select
        id={id}
        className="w-48"
        value={getStoredLanguage() ?? ""}
        onChange={(event) => {
          const value = event.target.value;
          setStoredLanguage(isLang(value) ? value : null);
          location.reload();
        }}
      >
        <option value="">{t("languageSystem", { language: languageName(resolveLanguage(null)) })}</option>
        {LANGUAGES.map(({ tag, name }) => (
          <option key={tag} value={tag} lang={tag}>
            {name}
          </option>
        ))}
      </Select>
    </>
  );
}

function ThemeSelect() {
  const [theme, setTheme] = useThemePreference();
  return <SegmentedControl label={t("themeLabel")} value={theme} options={THEME_OPTIONS} onChange={setTheme} compact />;
}
