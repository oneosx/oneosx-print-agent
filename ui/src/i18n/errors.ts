// Translations of the agent's stable error codes (crates/agent/src/error.rs)
// plus SDK-only codes. Add every new code here in both languages. Keep each
// message one short, plain sentence.

import { lang } from "./index";

const zhCN = {
  not_found: "内容不存在。",
  bad_request: "请求有误。",
  payload_too_large: "内容太大。",
  internal: "打印助手出错了。",
  unauthorized: "授权已失效，请重新配对。",
  origin_not_authorized: "这个网站还没有打印权限。",
  origin_denied: "打印权限被拒绝。",
  authorization_timeout: "授权超时，请在电脑上确认。",
  forbidden_host: "访问地址不被允许。",
  pairing_code_invalid: "二维码已失效，请重新扫码。",
  lan_disabled: "请先开启局域网访问。",
  ports_exhausted: "端口 19100–19109 全被占用，服务无法启动。",
  listen_failed: "服务无法启动。",
  printer_not_found: "找不到打印机。",
  printer_offline: "打印机离线。",
  printer_paused: "打印机已暂停。",
  printer_error: "打印机故障，请检查纸张和机盖。",
  unsupported_language: "这台打印机不支持该内容。",
  system_printer_read_only: "系统打印机不能删除或改名。",
  invalid_printer_config: "打印机设置有误。",
  job_not_found: "找不到任务。",
  job_not_cancelable: "任务已发出，无法取消。",
  job_canceled: "任务已取消。",
  queue_full: "队列已满，请稍后再试。",
  wait_timeout: "等待超时，任务已取消。",
  client_disconnected: "连接断开，任务已取消。",
  empty_content: "没有可打印的内容。",
  invalid_base64: "数据不是有效的 Base64。",
  unknown_encoding: "不支持该编码。",
  unencodable_text: "有字符无法按该编码打印。",
  invalid_label: "标签设置有误。",
  label_overflow: "内容超出标签。",
  invalid_barcode: "条码内容有误。",
  connect_failed: "连不上打印机。",
  connect_timeout: "连接打印机超时。",
  write_failed: "发送到打印机失败。",
  spooler_error: "系统打印服务出错。",
  agent_not_found: "找不到打印助手，请确认已运行。",
  network_error: "网络异常，连不上打印助手。",
} as const;

export type ErrorCode = keyof typeof zhCN;

const en: Record<ErrorCode, string> = {
  not_found: "Not found.",
  bad_request: "Invalid request.",
  payload_too_large: "Content too large.",
  internal: "Something went wrong in the print agent.",
  unauthorized: "Access expired. Pair again.",
  origin_not_authorized: "This site can't print yet.",
  origin_denied: "Printing was denied.",
  authorization_timeout: "Approval timed out. Confirm on the computer.",
  forbidden_host: "Address not allowed.",
  pairing_code_invalid: "QR code expired. Scan again.",
  lan_disabled: "Turn on LAN access first.",
  ports_exhausted: "Ports 19100–19109 are all taken. The service can't start.",
  listen_failed: "The service can't start.",
  printer_not_found: "Printer not found.",
  printer_offline: "Printer is offline.",
  printer_paused: "Printer is paused.",
  printer_error: "Printer error. Check paper and cover.",
  unsupported_language: "This printer can't print this content.",
  system_printer_read_only: "System printers can't be removed or renamed.",
  invalid_printer_config: "Invalid printer settings.",
  job_not_found: "Job not found.",
  job_not_cancelable: "Already sent; can't cancel.",
  job_canceled: "Job canceled.",
  queue_full: "Queue is full. Try again later.",
  wait_timeout: "Timed out; job canceled.",
  client_disconnected: "Connection lost; job canceled.",
  empty_content: "Nothing to print.",
  invalid_base64: "Data is not valid Base64.",
  unknown_encoding: "Unsupported encoding.",
  unencodable_text: "Some characters can't be printed in this encoding.",
  invalid_label: "Invalid label settings.",
  label_overflow: "Content doesn't fit the label.",
  invalid_barcode: "Invalid barcode content.",
  connect_failed: "Can't reach the printer.",
  connect_timeout: "Printer connection timed out.",
  write_failed: "Couldn't send to the printer.",
  spooler_error: "System print service error.",
  agent_not_found: "Print agent not found. Make sure it's running.",
  network_error: "Network error. Can't reach the print agent.",
};

const catalogs: Record<typeof lang, Record<ErrorCode, string>> = { "zh-CN": zhCN, en };

/** Localized text for an error code; unknown codes fall back to `message`. */
export function errorText(code: string, message?: string): string {
  return code in catalogs[lang] ? catalogs[lang][code as ErrorCode] : (message ?? code);
}
