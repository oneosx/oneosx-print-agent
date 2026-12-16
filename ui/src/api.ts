// Every type exchanged with the Rust side lives in this file.

import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";

/** Mirrors `ServiceStatus` in `src-tauri/src/service.rs`. */
export type ServiceStatus =
  | { state: "running"; port: number }
  | { state: "failed"; code: ServiceErrorCode; message: string };

/** Mirrors `BindError::code` in `crates/agent/src/server.rs`. */
export type ServiceErrorCode = "ports_exhausted" | "listen_failed";

export function getServiceStatus(): Promise<ServiceStatus> {
  return invoke<ServiceStatus>("service_status");
}

export { getVersion };
