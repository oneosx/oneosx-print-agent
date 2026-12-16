/** Constants shared with the agent; each one names its Rust counterpart. */

/** Value of `name` in the agent's health response; `SERVICE_NAME` in `crates/agent/src/lib.rs`. */
export const SERVICE_NAME = "oneosx-print-agent";

/** API version this SDK speaks. */
export const API_VERSION = "v1";

/** Ports the agent tries in order; must match `DEFAULT_PORTS` in `crates/agent/src/server.rs`. */
export const DEFAULT_PORTS: readonly number[] = Array.from({ length: 10 }, (_, i) => 19100 + i);
