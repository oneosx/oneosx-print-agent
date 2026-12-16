import { Check, Copy, X } from "lucide-react";
import { useEffect, useState } from "react";

import { t } from "../i18n/desktop";
import { Button } from "./ui";

const FEEDBACK_MS = 2000;

/** Copies `text`; the label reports the result in place, so it also works inside dialogs. */
export function CopyButton({ text }: { text: string }) {
  const [result, setResult] = useState<"idle" | "copied" | "failed">("idle");

  useEffect(() => {
    if (result === "idle") return;
    const timer = window.setTimeout(() => {
      setResult("idle");
    }, FEEDBACK_MS);
    return () => {
      window.clearTimeout(timer);
    };
  }, [result]);

  return (
    <Button
      size="sm"
      variant={result === "failed" ? "dangerGhost" : "secondary"}
      icon={result === "copied" ? Check : result === "failed" ? X : Copy}
      className="min-w-20"
      onClick={() => {
        navigator.clipboard.writeText(text).then(
          () => {
            setResult("copied");
          },
          () => {
            setResult("failed");
          },
        );
      }}
    >
      <span aria-live="polite">
        {result === "copied" ? t("copied") : result === "failed" ? t("copyFailed") : t("copy")}
      </span>
    </Button>
  );
}
