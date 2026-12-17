import { Bluetooth, ChevronRight, Code, Wifi, type LucideIcon } from "lucide-react";
import { useId } from "react";

import { serverMode } from "../api";
import { t, type DesktopMessageKey } from "../i18n/desktop";
import type { Page } from "./App";
import { CopyButton } from "./CopyButton";
import { useStore } from "./store";
import { Button, Card, PageHeader, Section } from "./ui";

export function HelpPage({ onNavigate }: { onNavigate: (page: Page) => void }) {
  const { state } = useStore();
  const defaultPrinter = state.printers.find((p) => p.isDefault);

  return (
    <>
      <PageHeader title={t("pageHelp")} />

      <div className="mb-8">
        <SdkSnippet printerId={defaultPrinter?.id ?? null} />
      </div>

      <Section title={t("helpPhoneTitle")}>
        <Card className="divide-y divide-line">
          <PhoneRow
            icon={Wifi}
            title={t("helpPhoneLanTitle")}
            text={serverMode ? t("helpPhoneLanTextServer") : t("helpPhoneLanText")}
            action={t("helpPhoneLanAction")}
            onAction={() => {
              onNavigate("access");
            }}
          />
          <PhoneRow
            icon={Bluetooth}
            title={t("helpPhoneBluetoothTitle")}
            text={t("helpPhoneBluetoothText")}
            action={t("helpPhoneBluetoothAction")}
            onAction={() => {
              onNavigate("settings");
            }}
          />
        </Card>
      </Section>

      <Section title={t("helpFaqTitle")}>
        <Card className="divide-y divide-line">
          {FAQ.map(([question, answer]) => (
            <FaqItem key={question} question={t(question)} answer={t(answer)} />
          ))}
        </Card>
      </Section>
    </>
  );
}

const FAQ: readonly (readonly [DesktopMessageKey, DesktopMessageKey])[] = [
  ["faqNoResponseQ", "faqNoResponseA"],
  ["faqLocalNetworkQ", "faqLocalNetworkA"],
  ["faqSubmittedQ", "faqSubmittedA"],
  ["faqCalibrationQ", "faqCalibrationA"],
  ["faqOffsetQ", "faqOffsetA"],
  ["faqReceiptBlankQ", "faqReceiptBlankA"],
  ["faqTemplateQ", "faqTemplateA"],
  ["faqPreviewQ", "faqPreviewA"],
  ["faqGarbledQ", "faqGarbledA"],
  ["faqRemovedQ", "faqRemovedA"],
  ["faqBluetoothQ", "faqBluetoothA"],
  ["faqRelayQ", "faqRelayA"],
  ["faqForwardQ", "faqForwardA"],
  ["faqShareQ", "faqShareA"],
  ["faqRawPortQ", "faqRawPortA"],
  // The server runs as a system service; it has no autostart setting.
  ...(serverMode ? [] : [["faqAutostartQ", "faqAutostartA"] as const]),
  ["faqPortQ", "faqPortA"],
];

function PhoneRow({
  icon: Icon,
  title,
  text,
  action,
  onAction,
}: {
  icon: LucideIcon;
  title: string;
  text: string;
  action: string;
  onAction: () => void;
}) {
  const titleId = useId();
  return (
    <div className="flex items-start gap-3 px-4 py-3.5">
      <span className="flex size-8 shrink-0 items-center justify-center rounded-lg border border-line bg-surface-2 text-fg-muted">
        <Icon className="size-4" strokeWidth={1.8} aria-hidden />
      </span>
      <div className="min-w-0 flex-1">
        <h3 id={titleId} className="text-sm leading-5 font-medium text-fg">
          {title}
        </h3>
        <p className="mt-0.5 text-[13px] leading-5 text-fg-muted">{text}</p>
      </div>
      <Button size="sm" variant="ghost" aria-describedby={titleId} onClick={onAction}>
        {action}
      </Button>
    </div>
  );
}

/** Native disclosure: keyboard and screen-reader behavior for free. */
function FaqItem({ question, answer }: { question: string; answer: string }) {
  return (
    <details className="group first:rounded-t-xl last:rounded-b-xl">
      <summary className="focus-ring flex cursor-default list-none items-center gap-2 rounded-[inherit] px-4 py-3 text-sm font-medium text-fg transition-colors duration-150 select-none group-open:pb-1.5 hover:bg-surface-2/50 [&::-webkit-details-marker]:hidden">
        <ChevronRight
          className="size-4 shrink-0 text-fg-subtle transition-transform duration-150 group-open:rotate-90"
          strokeWidth={1.9}
          aria-hidden
        />
        {question}
      </summary>
      <p className="px-4 pb-3.5 pl-10 text-[13px] leading-5 text-fg-muted">{answer}</p>
    </details>
  );
}

function SdkSnippet({ printerId }: { printerId: string | null }) {
  // Pages elsewhere on the LAN reach the server at the address this page
  // came from, with a device token from pairing instead of an origin prompt.
  const connect = serverMode
    ? [
        `const agent = await connect({`,
        `  baseUrl: ${JSON.stringify(location.origin)}, // ${t("sdkCommentServer")}`,
        `  token, // ${t("sdkCommentToken")}`,
        `});`,
      ]
    : [`const agent = await connect(); // ${t("sdkCommentConnect")}`];
  const lines = [
    `import { connect } from "@oneosx/print-agent";`,
    ``,
    ...connect,
    `const job = await agent.print({`,
    `  printer: ${JSON.stringify(printerId ?? "printer-id")}, // ${t("sdkCommentPrinter")}`,
    `  content: {`,
    `    type: "label",`,
    `    label: {`,
    `      widthMm: 100,`,
    `      heightMm: 150,`,
    `      title: order.carrier,`,
    `      barcode: { value: order.waybillNo },`,
    `      lines: [order.receiver, order.address],`,
    `    },`,
    `  },`,
    `  idempotencyKey: order.id, // ${t("sdkCommentIdempotency")}`,
    `});`,
    `await job.done(); // ${t("sdkCommentDone")}`,
  ];

  return (
    <Card className="overflow-hidden">
      <div className="flex items-start justify-between gap-4 p-5 pb-4">
        <div className="min-w-0">
          <h2 className="flex items-center gap-2 text-[15px] font-semibold text-fg">
            <Code className="size-4 text-fg-subtle" strokeWidth={1.9} aria-hidden />
            {t("sdkTitle")}
          </h2>
          <p className="mt-1 text-sm text-fg-muted">{t("sdkDescription")}</p>
          {serverMode && <p className="mt-1 text-[13px] leading-5 text-fg-subtle">{t("sdkHttpsNote")}</p>}
        </div>
        <CopyButton text={lines.join("\n")} />
      </div>
      <pre className="overflow-x-auto border-t border-line bg-well px-5 py-4 font-mono text-[12.5px] leading-[1.7] text-fg">
        <code>
          {lines.map((line, index) => {
            const comment = line.indexOf(" // ");
            return (
              <span key={index} className="block">
                {comment < 0 ? (
                  line || " "
                ) : (
                  <>
                    {line.slice(0, comment)}
                    <span className="text-fg-subtle">{line.slice(comment)}</span>
                  </>
                )}
              </span>
            );
          })}
        </code>
      </pre>
    </Card>
  );
}
