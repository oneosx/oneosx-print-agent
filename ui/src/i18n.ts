// User-facing text of the web UI. Native text (tray, dialogs) lives in
// `src-tauri/src/i18n.rs`.

const zhCN = {
  appName: "oneosx 打印助手",
  version: "版本 {version}",
  serviceTitle: "打印服务",
  serviceStarting: "正在启动…",
  serviceRunning: "运行中",
  serviceFailed: "未运行",
  serviceAddress: "本机地址",
  serviceHint: "网页通过 JS SDK 连接这个地址。目前只接受本机访问，局域网访问会在设备配对功能上线后开放。",
  "error.ports_exhausted": "端口 19100–19109 都被其他程序占用，打印服务无法启动。请关闭占用端口的程序后重新打开打印助手。",
  "error.listen_failed": "打印服务无法监听本机端口。",
  errorDetail: "详细信息：{message}",
  ipcFailed: "无法读取打印服务状态：{message}",
} as const;

export type MessageKey = keyof typeof zhCN;

const en: Record<MessageKey, string> = {
  appName: "oneosx Print Agent",
  version: "Version {version}",
  serviceTitle: "Print service",
  serviceStarting: "Starting…",
  serviceRunning: "Running",
  serviceFailed: "Not running",
  serviceAddress: "Local address",
  serviceHint:
    "Web pages connect to this address through the JS SDK. Only this computer can reach it for now; LAN access opens once device pairing ships.",
  "error.ports_exhausted":
    "Ports 19100–19109 are all taken by other programs, so the print service cannot start. Close the program using them and restart the print agent.",
  "error.listen_failed": "The print service cannot listen on a local port.",
  errorDetail: "Details: {message}",
  ipcFailed: "Cannot read the print service status: {message}",
};

const catalogs: Record<"zh-CN" | "en", Record<MessageKey, string>> = { "zh-CN": zhCN, en };

export const lang: keyof typeof catalogs = navigator.language.toLowerCase().startsWith("zh")
  ? "zh-CN"
  : "en";

export function t(key: MessageKey, params: Record<string, string | number> = {}): string {
  return catalogs[lang][key].replace(/\{(\w+)\}/g, (match, name: string) =>
    name in params ? String(params[name]) : match,
  );
}
