/**
 * Browser SDK for the oneosx print agent.
 *
 * A page on the same computer calls `connect()`, which finds the agent by
 * probing its port range on the loopback address and asks the operator to
 * approve the page's origin. Pages with a fallback agent pass `endpoints` in
 * order of preference. Paired devices pass `baseUrl` and the token from
 * `pair()` instead. Phones without network access to the agent use
 * `pairBluetooth()` and `connectBluetooth()`. Phones and backends outside the
 * agent's network pair with `pairRelay()` and pass the credentials to
 * `connect({ relay })`, which reaches the agent through its cloud relay.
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
export type {
  Agent,
  ConnectOptions,
  DesignOptions,
  DoneOptions,
  Job,
  PairOptions,
  PreviewOptions,
  ReconnectOptions,
  SubscribeHandlers,
} from "./client";
export { parseRelayLink, pairRelay } from "./relay";
export type { RelayCredentials, RelayLink, RelayPairOptions } from "./relay";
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
  BarcodeElement,
  BarcodeKind,
  BarcodeSymbology,
  Calibration,
  Capabilities,
  ColorMode,
  CommandLanguage,
  ContentType,
  Device,
  Duplex,
  ElementBase,
  FontFamily,
  Halftone,
  Health,
  ImageElement,
  JobError,
  JobOutputInfo,
  JobRecord,
  JobSource,
  JobState,
  LabelTemplate,
  LineElement,
  LineStyle,
  Margins,
  Media,
  Orientation,
  PairResult,
  Paper,
  PaperSize,
  Preview,
  PreviewPage,
  PrintContent,
  PrintOptions,
  PrintRequest,
  PrintTemplate,
  Printer,
  PrinterKind,
  PrinterProfile,
  PrinterProtocol,
  PrinterState,
  PrinterStatus,
  RectElement,
  Rotation,
  Scale,
  SpoolerJobStatus,
  StatusDetail,
  TableColumn,
  TableElement,
  TemplateBackground,
  TemplateData,
  TemplateElement,
  TemplatePage,
  TextElement,
  Tray,
} from "./types";
