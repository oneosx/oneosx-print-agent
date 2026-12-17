// Desktop state: initial loads over IPC, then kept current purely by the
// `agent-event` / `log` Tauri events and the results of the user's own
// commands. There is no polling and no manual refresh. On the server's admin
// page, a dropped event stream reloads the snapshots once it is back.

import {
  createContext,
  useContext,
  useEffect,
  useMemo,
  useReducer,
  type Dispatch,
  type ReactNode,
} from "react";

import * as api from "../api";
import type {
  AgentEvent,
  AgentSettings,
  ApprovedOrigin,
  BluetoothStatus,
  Device,
  IpcError,
  JobRecord,
  JobState,
  LogLine,
  NewNetworkPrinter,
  NewRawPort,
  OriginRequest,
  Pairing,
  PeerConnection,
  Printer,
  PrinterUpdate,
  RawPort,
  RelayInfo,
  RelayPairing,
  ServiceStatus,
  SettingsUpdate,
  UpdateStatus,
} from "../api";

/** Matches the agent's in-memory record limit and the shell's log buffer. */
export const MAX_JOBS = 500;
export const MAX_LOGS = 500;

export type Load = { status: "loading" } | { status: "ready" } | { status: "error"; error: IpcError };

export interface Info {
  version: string;
  dataDir: string;
  portable: boolean;
}

export interface State {
  info: Info | null;
  service: ServiceStatus | null;
  bluetooth: BluetoothStatus | null;
  update: UpdateStatus | null;
  overviewLoad: Load;
  printers: Printer[];
  printersLoad: Load;
  /** Newest first. */
  jobs: JobRecord[];
  jobsLoad: Load;
  origins: ApprovedOrigin[];
  originsLoad: Load;
  /** Pending origin requests, oldest first. */
  requests: OriginRequest[];
  requestsLoad: Load;
  /** Requests resolved while the initial list was in flight. */
  resolvedRequests: ReadonlySet<string>;
  devices: Device[];
  devicesLoad: Load;
  settings: AgentSettings | null;
  relay: RelayInfo | null;
  relayLoad: Load;
  rawPorts: RawPort[];
  rawPortsLoad: Load;
  /** `null` until loaded, and always on the server (no autostart there). */
  autostart: boolean | null;
  settingsLoad: Load;
  /** Oldest first. */
  logs: LogLine[];
  logsLoad: Load;
  /** Subscribing to live events failed; the UI would silently go stale. */
  liveError: IpcError | null;
}

const loading: Load = { status: "loading" };
const ready: Load = { status: "ready" };

const initialState: State = {
  info: null,
  service: null,
  bluetooth: null,
  update: null,
  overviewLoad: loading,
  printers: [],
  printersLoad: loading,
  jobs: [],
  jobsLoad: loading,
  origins: [],
  originsLoad: loading,
  requests: [],
  requestsLoad: loading,
  resolvedRequests: new Set(),
  devices: [],
  devicesLoad: loading,
  settings: null,
  relay: null,
  relayLoad: loading,
  rawPorts: [],
  rawPortsLoad: loading,
  autostart: null,
  settingsLoad: loading,
  logs: [],
  logsLoad: loading,
  liveError: null,
};

type LoadKey =
  | "overviewLoad"
  | "printersLoad"
  | "jobsLoad"
  | "originsLoad"
  | "requestsLoad"
  | "devicesLoad"
  | "settingsLoad"
  | "relayLoad"
  | "rawPortsLoad"
  | "logsLoad";

type Action =
  | { type: "event"; event: AgentEvent }
  | { type: "log"; line: LogLine }
  | { type: "loadFailed"; key: LoadKey; error: IpcError }
  | { type: "liveFailed"; error: IpcError }
  | { type: "liveRestored" }
  | { type: "overviewLoaded"; overview: api.Overview }
  | { type: "printersLoaded"; printers: Printer[] }
  | { type: "jobsLoaded"; jobs: JobRecord[] }
  | { type: "originsLoaded"; origins: ApprovedOrigin[] }
  | { type: "requestsLoaded"; requests: OriginRequest[] }
  | { type: "devicesLoaded"; devices: Device[] }
  | { type: "settingsLoaded"; settings: api.Settings }
  | { type: "logsLoaded"; logs: LogLine[] }
  | { type: "relayLoaded"; relay: RelayInfo }
  | { type: "rawPortsLoaded"; ports: RawPort[] }
  | { type: "rawPortUpserted"; port: RawPort }
  | { type: "rawPortRemoved"; id: string }
  | { type: "printerUpserted"; printer: Printer }
  | { type: "printerRemoved"; id: string }
  | { type: "defaultPrinterSet"; id: string | null }
  | { type: "jobUpserted"; job: JobRecord }
  | { type: "originRevoked"; origin: string }
  | { type: "requestAnswered"; id: string }
  | { type: "deviceRevoked"; id: string }
  | { type: "updateChecked"; update: UpdateStatus };

const STATE_RANK: Record<JobState, number> = {
  queued: 0,
  sending: 1,
  submitted: 2,
  printed: 3,
  failed: 3,
  canceled: 3,
  expired: 3,
};

function time(iso: string): number {
  const value = Date.parse(iso);
  return Number.isNaN(value) ? 0 : value;
}

/** Whether `next` describes a later point in the job's life than `current`. */
function supersedes(current: JobRecord, next: JobRecord): boolean {
  const delta = time(next.updatedAt) - time(current.updatedAt);
  if (delta !== 0) return delta > 0;
  return STATE_RANK[next.state] >= STATE_RANK[current.state];
}

function upsertJob(jobs: JobRecord[], job: JobRecord): JobRecord[] {
  const index = jobs.findIndex((j) => j.id === job.id);
  if (index >= 0) {
    const current = jobs[index];
    if (current && !supersedes(current, job)) return jobs;
    const next = jobs.slice();
    next[index] = job;
    return next;
  }
  // Newest first; new jobs normally land at the front.
  const created = time(job.createdAt);
  let at = 0;
  while (at < jobs.length && time(jobs[at]?.createdAt ?? "") > created) at += 1;
  const next = jobs.slice(0, at);
  next.push(job, ...jobs.slice(at));
  return next.length > MAX_JOBS ? next.slice(0, MAX_JOBS) : next;
}

function mergeJobs(current: JobRecord[], loaded: JobRecord[]): JobRecord[] {
  // Events that raced the initial load are folded into the snapshot.
  return current.reduce(upsertJob, loaded.slice(0, MAX_JOBS));
}

function logKey(line: LogLine): string {
  return `${line.time}\u0000${line.level}\u0000${line.target}\u0000${line.message}`;
}

function capLogs(logs: LogLine[]): LogLine[] {
  return logs.length > MAX_LOGS ? logs.slice(logs.length - MAX_LOGS) : logs;
}

function reduce(state: State, action: Action): State {
  switch (action.type) {
    case "event":
      return reduceEvent(state, action.event);
    case "log":
      return { ...state, logs: capLogs([...state.logs, action.line]) };
    case "loadFailed":
      return { ...state, [action.key]: { status: "error", error: action.error } };
    case "liveFailed":
      return { ...state, liveError: action.error };
    case "liveRestored":
      // Requests resolved while offline would linger in a merge; reload the
      // list as if for the first time. The other snapshots replace or merge.
      return { ...state, liveError: null, requestsLoad: loading, resolvedRequests: new Set() };
    case "overviewLoaded": {
      const { service, bluetooth, update, ...info } = action.overview;
      return { ...state, info, service, bluetooth, update, overviewLoad: ready };
    }
    case "printersLoaded":
      return { ...state, printers: action.printers, printersLoad: ready };
    case "jobsLoaded":
      return { ...state, jobs: mergeJobs(state.jobs, action.jobs), jobsLoad: ready };
    case "originsLoaded":
      return { ...state, origins: action.origins, originsLoad: ready };
    case "requestsLoaded": {
      const known = new Set(action.requests.map((r) => r.id));
      const requests = [...action.requests, ...state.requests.filter((r) => !known.has(r.id))].filter(
        (r) => !state.resolvedRequests.has(r.id),
      );
      return { ...state, requests, requestsLoad: ready, resolvedRequests: new Set() };
    }
    case "devicesLoaded":
      return { ...state, devices: action.devices, devicesLoad: ready };
    case "settingsLoaded": {
      const { autostart, ...settings } = action.settings;
      return { ...state, settings, autostart: autostart ?? null, settingsLoad: ready };
    }
    case "logsLoaded": {
      const seen = new Set(action.logs.map(logKey));
      const live = state.logs.filter((line) => !seen.has(logKey(line)));
      return { ...state, logs: capLogs([...action.logs, ...live]), logsLoad: ready };
    }
    case "relayLoaded":
      return { ...state, relay: action.relay, relayLoad: ready };
    case "rawPortsLoaded":
      return { ...state, rawPorts: action.ports, rawPortsLoad: ready };
    case "rawPortUpserted": {
      const exists = state.rawPorts.some((p) => p.id === action.port.id);
      const rawPorts = exists
        ? state.rawPorts.map((p) => (p.id === action.port.id ? action.port : p))
        : [...state.rawPorts, action.port];
      return { ...state, rawPorts };
    }
    case "rawPortRemoved":
      return { ...state, rawPorts: state.rawPorts.filter((p) => p.id !== action.id) };
    case "printerUpserted": {
      const exists = state.printers.some((p) => p.id === action.printer.id);
      const printers = exists
        ? state.printers.map((p) => (p.id === action.printer.id ? action.printer : p))
        : [...state.printers, action.printer];
      return { ...state, printers };
    }
    case "printerRemoved":
      return { ...state, printers: state.printers.filter((p) => p.id !== action.id) };
    case "defaultPrinterSet": {
      const { id } = action;
      const settings = state.settings && { ...state.settings, defaultPrinter: id };
      // Clearing the choice falls back to the OS default, which only the
      // agent knows; its `printers` event brings the new marker.
      const printers =
        id === null ? state.printers : state.printers.map((p) => ({ ...p, isDefault: p.id === id }));
      return { ...state, settings, printers };
    }
    case "jobUpserted":
      return { ...state, jobs: upsertJob(state.jobs, action.job) };
    case "originRevoked":
      return { ...state, origins: state.origins.filter((o) => o.origin !== action.origin) };
    case "requestAnswered":
      return resolveRequest(state, action.id);
    case "deviceRevoked":
      return { ...state, devices: state.devices.filter((d) => d.id !== action.id) };
    case "updateChecked":
      return { ...state, update: action.update };
  }
}

function resolveRequest(state: State, id: string): State {
  const requests = state.requests.filter((r) => r.id !== id);
  if (state.requestsLoad.status !== "loading") return { ...state, requests };
  const resolvedRequests = new Set(state.resolvedRequests).add(id);
  return { ...state, requests, resolvedRequests };
}

function reduceEvent(state: State, event: AgentEvent): State {
  switch (event.type) {
    case "job":
      return { ...state, jobs: upsertJob(state.jobs, event.job) };
    case "printers":
      return { ...state, printers: event.printers };
    case "service":
      return { ...state, service: event.service };
    case "originRequested":
      if (state.requests.some((r) => r.id === event.request.id)) return state;
      return { ...state, requests: [...state.requests, event.request] };
    case "originRequestResolved":
      return resolveRequest(state, event.id);
    case "devices":
      return { ...state, devices: event.devices };
    case "origins":
      return { ...state, origins: event.origins };
    case "settings":
      return { ...state, settings: event.settings };
    case "bluetooth":
      return { ...state, bluetooth: event.bluetooth };
    case "relay":
      return { ...state, relay: event.relay, relayLoad: ready };
    case "rawPorts":
      return { ...state, rawPorts: event.ports, rawPortsLoad: ready };
    case "update":
      return { ...state, update: event.update };
    // The designer page follows these itself (`getDesignRequest`).
    case "designRequested":
    case "designEnded":
      return state;
  }
}

/** Commands that also apply their result locally; events confirm it later. */
export interface Actions {
  addNetworkPrinter: (printer: NewNetworkPrinter) => Promise<Printer>;
  updatePrinter: (id: string, update: PrinterUpdate) => Promise<Printer>;
  removePrinter: (id: string) => Promise<void>;
  restorePrinter: (id: string) => Promise<void>;
  setDefaultPrinter: (id: string | null) => Promise<void>;
  testPrint: (id: string) => Promise<JobRecord>;
  printCalibrationPage: (id: string) => Promise<JobRecord>;
  cancelJob: (id: string) => Promise<JobRecord>;
  revokeOrigin: (origin: string) => Promise<void>;
  answerOriginRequest: (id: string, allow: boolean) => Promise<void>;
  createPairing: () => Promise<Pairing>;
  revokeDevice: (id: string) => Promise<void>;
  updateSettings: (update: SettingsUpdate) => Promise<void>;
  checkUpdates: () => Promise<UpdateStatus>;
  connectPeer: (link: string) => Promise<PeerConnection>;
  addPeerPrinters: (peer: string, printers: string[]) => Promise<Printer[]>;
  setRelay: (url: string | null, enabled: boolean) => Promise<RelayInfo>;
  createRelayPairing: () => Promise<RelayPairing>;
  setPrinterShared: (id: string, shared: boolean) => Promise<Printer>;
  addRawPort: (port: NewRawPort) => Promise<RawPort>;
  removeRawPort: (id: string) => Promise<void>;
}

function createActions(dispatch: Dispatch<Action>): Actions {
  return {
    async addNetworkPrinter(printer) {
      const added = await api.addNetworkPrinter(printer);
      dispatch({ type: "printerUpserted", printer: added });
      return added;
    },
    async updatePrinter(id, update) {
      const updated = await api.updatePrinter(id, update);
      dispatch({ type: "printerUpserted", printer: updated });
      return updated;
    },
    async removePrinter(id) {
      await api.removePrinter(id);
      dispatch({ type: "printerRemoved", id });
    },
    // The agent's `printers` event brings the restored printer.
    restorePrinter: api.restorePrinter,
    async setDefaultPrinter(id) {
      await api.setDefaultPrinter(id);
      dispatch({ type: "defaultPrinterSet", id });
    },
    async testPrint(id) {
      const job = await api.testPrint(id);
      dispatch({ type: "jobUpserted", job });
      return job;
    },
    async printCalibrationPage(id) {
      const job = await api.printCalibrationPage(id);
      dispatch({ type: "jobUpserted", job });
      return job;
    },
    async cancelJob(id) {
      const job = await api.cancelJob(id);
      dispatch({ type: "jobUpserted", job });
      return job;
    },
    async revokeOrigin(origin) {
      await api.revokeOrigin(origin);
      dispatch({ type: "originRevoked", origin });
    },
    async answerOriginRequest(id, allow) {
      await api.answerOriginRequest(id, allow);
      dispatch({ type: "requestAnswered", id });
    },
    createPairing: api.createPairing,
    async revokeDevice(id) {
      await api.revokeDevice(id);
      dispatch({ type: "deviceRevoked", id });
    },
    async updateSettings(update) {
      const settings = await api.updateSettings(update);
      dispatch({ type: "settingsLoaded", settings });
    },
    async checkUpdates() {
      const update = await api.checkUpdates();
      dispatch({ type: "updateChecked", update });
      return update;
    },
    connectPeer: api.connectPeer,
    async addPeerPrinters(peer, printers) {
      const added = await api.addPeerPrinters(peer, printers);
      for (const printer of added) dispatch({ type: "printerUpserted", printer });
      return added;
    },
    async setRelay(url, enabled) {
      const relay = await api.setRelay(url, enabled);
      dispatch({ type: "relayLoaded", relay });
      return relay;
    },
    createRelayPairing: api.createRelayPairing,
    async setPrinterShared(id, shared) {
      const printer = await api.setPrinterShared(id, shared);
      dispatch({ type: "printerUpserted", printer });
      return printer;
    },
    async addRawPort(port) {
      const added = await api.addRawPort(port);
      dispatch({ type: "rawPortUpserted", port: added });
      return added;
    },
    async removeRawPort(id) {
      await api.removeRawPort(id);
      dispatch({ type: "rawPortRemoved", id });
    },
  };
}

function load<T>(
  dispatch: Dispatch<Action>,
  key: LoadKey,
  request: () => Promise<T>,
  loaded: (value: T) => Action,
): void {
  request().then(
    (value) => {
      dispatch(loaded(value));
    },
    (reason: unknown) => {
      dispatch({ type: "loadFailed", key, error: api.toIpcError(reason) });
    },
  );
}

interface Store {
  state: State;
  actions: Actions;
}

const StoreContext = createContext<Store | null>(null);

export function StoreProvider({ children }: { children: ReactNode }) {
  const [state, dispatch] = useReducer(reduce, initialState);
  const actions = useMemo(() => createActions(dispatch), []);

  useEffect(() => {
    let disposed = false;
    const unlisten: api.UnlistenFn[] = [];
    const keep = (fn: api.UnlistenFn) => {
      if (disposed) fn();
      else unlisten.push(fn);
    };

    // Subscribe before loading so nothing that happens in between is lost;
    // the reducer folds racing events into the snapshots.
    const subscriptions = Promise.all([
      api.onAgentEvent((event) => {
        dispatch({ type: "event", event });
      }).then(keep),
      api.onLog((line) => {
        dispatch({ type: "log", line });
      }).then(keep),
    ]).catch((reason: unknown) => {
      dispatch({ type: "liveFailed", error: api.toIpcError(reason) });
    });

    const loadAll = () => {
      load(dispatch, "overviewLoad", api.getOverview, (overview) => ({ type: "overviewLoaded", overview }));
      load(dispatch, "printersLoad", api.listPrinters, (printers) => ({ type: "printersLoaded", printers }));
      load(dispatch, "jobsLoad", api.listJobs, (jobs) => ({ type: "jobsLoaded", jobs }));
      load(dispatch, "originsLoad", api.listOrigins, (origins) => ({ type: "originsLoaded", origins }));
      load(dispatch, "requestsLoad", api.listOriginRequests, (requests) => ({
        type: "requestsLoaded",
        requests,
      }));
      load(dispatch, "devicesLoad", api.listDevices, (devices) => ({ type: "devicesLoaded", devices }));
      load(dispatch, "settingsLoad", api.getSettings, (settings) => ({ type: "settingsLoaded", settings }));
      load(dispatch, "relayLoad", api.getRelay, (relay) => ({ type: "relayLoaded", relay }));
      load(dispatch, "rawPortsLoad", api.listRawPorts, (ports) => ({ type: "rawPortsLoaded", ports }));
      load(dispatch, "logsLoad", api.getLogs, (logs) => ({ type: "logsLoaded", logs }));
    };

    void subscriptions.then(() => {
      if (!disposed) loadAll();
    });

    // Server mode only: events missed while the stream was down are
    // recovered from fresh snapshots.
    const unlistenLive = api.onLiveChange((live) => {
      if (live) {
        dispatch({ type: "liveRestored" });
        loadAll();
      } else {
        dispatch({ type: "liveFailed", error: new api.IpcError("network_error", "event stream disconnected") });
      }
    });

    return () => {
      disposed = true;
      unlistenLive();
      for (const fn of unlisten) fn();
    };
  }, []);

  const store = useMemo(() => ({ state, actions }), [state, actions]);
  return <StoreContext value={store}>{children}</StoreContext>;
}

export function useStore(): Store {
  const store = useContext(StoreContext);
  if (!store) throw new Error("useStore() must be used inside <StoreProvider>");
  return store;
}
