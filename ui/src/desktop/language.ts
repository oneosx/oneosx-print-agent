// Choices of the language pickers (settings and the sign-in screen).

import { LANGUAGES, languageName, resolveLanguage, type Lang } from "../i18n";
import { t } from "../i18n/desktop";
import type { SelectOption } from "./ui";

/** `""` follows the system; each language is shown by its own name. */
export const LANGUAGE_OPTIONS: readonly SelectOption<Lang | "">[] = [
  { value: "", label: t("languageSystem", { language: languageName(resolveLanguage(null)) }) },
  ...LANGUAGES.map(({ tag, name }) => ({ value: tag, label: name, lang: tag })),
];
