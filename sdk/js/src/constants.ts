/** Constants shared with the agent; each one names its Rust counterpart. */

/** Value of `name` in the agent's health response; `SERVICE_NAME` in `crates/agent/src/lib.rs`. */
export const SERVICE_NAME = "oneosx-print-agent";

/** API version this SDK speaks. */
export const API_VERSION = "v1";

/** Ports the agent tries in order; must match `DEFAULT_PORTS` in `crates/agent/src/server.rs`. */
export const DEFAULT_PORTS: readonly number[] = Array.from({ length: 10 }, (_, i) => 19100 + i);

/** Primary GATT service of the agent; `SERVICE_UUID` in `crates/agent/src/bluetooth/mod.rs`. */
export const BLUETOOTH_SERVICE_UUID = "6f6e656f-7378-4000-8000-7072696e7400";
/** Client → agent requests (write, encrypted); `REQUEST_UUID` there. */
export const BLUETOOTH_REQUEST_UUID = "6f6e656f-7378-4001-8000-7072696e7400";
/** Agent → client responses (notify); `RESPONSE_UUID` there. */
export const BLUETOOTH_RESPONSE_UUID = "6f6e656f-7378-4002-8000-7072696e7400";
/** Read: `{"name","version","api"}` like the health response; `INFO_UUID` there. */
export const BLUETOOTH_INFO_UUID = "6f6e656f-7378-4003-8000-7072696e7400";
