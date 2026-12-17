/**
 * Browser SDK for the oneosx print agent.
 *
 * A page on the same computer calls `connect()`, which finds the agent by
 * probing its port range on the loopback address and asks the operator to
 * approve the page's origin. Paired devices pass `baseUrl` and the token from
 * `pair()` instead. Phones without network access to the agent use
 * `pairBluetooth()` and `connectBluetooth()`.
 */

export {
  API_VERSION,
  BLUETOOTH_INFO_UUID,
  BLUETOOTH_REQUEST_UUID,
  BLUETOOTH_RESPONSE_UUID,
  BLUETOOTH_SERVICE_UUID,
  DEFAULT_PORTS,
  SERVICE_NAME,
} from "./constants";
export { ERROR_CODES, PrintAgentError } from "./errors";
export type { ErrorCode, PrintAgentErrorOptions } from "./errors";
export { connect, pair } from "./client";
export type { Agent, ConnectOptions, DoneOptions, Job, PairOptions, SubscribeHandlers } from "./client";
export { connectBluetooth, pairBluetooth } from "./bluetooth";
export type {
  BluetoothAgent,
  BluetoothCharacteristicLike,
  BluetoothCharacteristicProperties,
  BluetoothConnectOptions,
  BluetoothDeviceLike,
  BluetoothGattServerLike,
  BluetoothLike,
  BluetoothPairOptions,
  BluetoothPairResult,
  BluetoothServiceLike,
} from "./bluetooth";
export type {
  Barcode,
  BarcodeKind,
  Capabilities,
  ColorMode,
  CommandLanguage,
  ContentType,
  Device,
  Duplex,
  Halftone,
  Health,
  JobError,
  JobRecord,
  JobSource,
  JobState,
  LabelTemplate,
  Media,
  Orientation,
  PairResult,
  Paper,
  PaperSize,
  PrintContent,
  PrintOptions,
  PrintRequest,
  Printer,
  PrinterKind,
  PrinterProfile,
  PrinterProtocol,
  PrinterState,
  PrinterStatus,
  Scale,
  SpoolerJobStatus,
  StatusDetail,
  Tray,
} from "./types";
