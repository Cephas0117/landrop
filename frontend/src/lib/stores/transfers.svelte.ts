import type { HistoryEntry, IncomingTransfer, ProgressUpdate, QueuedTransfer } from "../ipc";

export interface TransferProgress {
  bytesSent: number;
  totalBytes: number;
  speedBps: number;
  etaSecs: number;
  filesDone: number;
  filesTotal: number;
}

export interface Transfer {
  id: string;
  peerId: string;
  peerName: string;
  direction: "Send" | "Receive";
  status: "Pending" | "Queued" | "Transferring" | HistoryEntry["status"];
  progress: TransferProgress;
  name: string;
  error?: string;
  directory?: string;
}

export const statusLabels: Record<Transfer["status"], string> = {
  Pending: "等待接收确认",
  Queued: "等待传输",
  Transferring: "传输中",
  Completed: "已完成",
  Failed: "失败",
  Canceled: "已取消",
};

function progress(data: IncomingTransfer | HistoryEntry | ProgressUpdate): TransferProgress {
  return {
    bytesSent: "bytes_sent" in data ? data.bytes_sent : 0,
    totalBytes: data.total_bytes,
    speedBps: "speed_bps" in data ? data.speed_bps : 0,
    etaSecs: "eta_secs" in data ? data.eta_secs : 0,
    filesDone: "files_done" in data ? data.files_done : 0,
    filesTotal: data.files_total,
  };
}

function fromPayload(data: IncomingTransfer | QueuedTransfer | HistoryEntry): Transfer {
  return {
    id: "id" in data ? data.id : data.transfer_id,
    peerId: data.peer_id,
    peerName: data.peer_name,
    name: data.transfer_name || `${data.files_total} 个文件`,
    direction: "direction" in data ? data.direction : "Receive",
    status: "status" in data ? data.status : "direction" in data ? "Queued" : "Pending",
    progress: progress(data),
    error: "error" in data ? data.error ?? undefined : undefined,
  };
}

export function finished(t: Transfer): boolean {
  return t.status === "Completed" || t.status === "Failed" || t.status === "Canceled";
}

let _transfers = $state<Map<string, Transfer>>(new Map());

export const transfers = {
  get map() {
    return _transfers;
  },

  asList(): Transfer[] {
    return [..._transfers.values()];
  },

  active(): Transfer[] {
    return this.asList().filter((t) => t.status !== "Pending" && !finished(t));
  },

  restore(history: HistoryEntry[]) {
    // Live events can arrive while the initial history snapshot is in flight.
    const restored = new Map(history.map((item) => [item.id, fromPayload(item)]));
    for (const [id, transfer] of _transfers) restored.set(id, transfer);
    _transfers = restored;
  },

  start(data: IncomingTransfer | QueuedTransfer, directory?: string) {
    const current = _transfers.get(data.transfer_id);
    if (current && current.status !== "Pending") return;
    _transfers = new Map(_transfers).set(data.transfer_id, { ...fromPayload(data), directory });
  },

  updateProgress(data: ProgressUpdate) {
    const t = _transfers.get(data.transfer_id);
    if (!t || finished(t) || t.status === "Pending") return;
    _transfers = new Map(_transfers).set(t.id, { ...t, status: "Transferring", progress: progress(data) });
  },

  finish(id: string, status: HistoryEntry["status"], error?: string) {
    const t = _transfers.get(id);
    if (!t || finished(t)) return false;
    const next = new Map(_transfers);
    next.delete(id);
    next.set(id, { ...t, status, error });
    const history = [...next.values()].filter(finished);
    for (const old of history.slice(0, Math.max(0, history.length - 100))) next.delete(old.id);
    _transfers = next;
    return true;
  },
};
