import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { Peer } from "./stores/devices.svelte";

export interface AppInfo {
  device_id: string;
  device_name: string;
  fingerprint: string;
  receive_dir: string;
}

export interface PairingRequest {
  peer_id: string;
  peer_name: string;
  peer_fingerprint: string;
  session_id: string;
  pin: string;
}

export interface PairingOutgoing {
  peer_id: string;
  peer_name: string;
  session_id: string;
  pin: string;
}

export interface PairingResolved {
  session_id: string;
  accepted: boolean;
}

export interface IncomingTransfer {
  transfer_id: string;
  peer_id: string;
  peer_name: string;
  transfer_name: string;
  files_total: number;
  total_bytes: number;
}

export interface QueuedTransfer extends IncomingTransfer {
  direction: "Send" | "Receive";
}

export interface ProgressUpdate {
  transfer_id: string;
  bytes_sent: number;
  total_bytes: number;
  speed_bps: number;
  eta_secs: number;
  files_done: number;
  files_total: number;
}

export interface HistoryEntry extends Omit<QueuedTransfer, "transfer_id">, Omit<ProgressUpdate, "transfer_id"> {
  id: string;
  status: "Completed" | "Failed" | "Canceled";
  error?: string | null;
}

export const ipc = {
  async appBootstrap(): Promise<AppInfo> {
    return invoke("app_bootstrap");
  },

  async discoveryStart(): Promise<void> {
    return invoke("discovery_start");
  },

  async discoveryStop(): Promise<void> {
    return invoke("discovery_stop");
  },

  async listPeers(): Promise<Peer[]> {
    return invoke("list_peers");
  },

  async probeManualPeer(addr: string): Promise<Peer> {
    return invoke("probe_manual_peer", { addr });
  },

  async requestPair(peerId: string): Promise<void> {
    return invoke("request_pair", { peerId });
  },

  async acceptPair(sessionId: string): Promise<void> {
    return invoke("accept_pair", { sessionId });
  },

  async rejectPair(sessionId: string): Promise<void> {
    return invoke("reject_pair", { sessionId });
  },

  async queueSend(peerId: string, paths: string[]): Promise<string> {
    return invoke("queue_send", { peerId, paths });
  },

  async resolveIncoming(id: string, accepted: boolean): Promise<void> {
    return invoke("resolve_incoming", { id, accepted });
  },

  async cancelTransfer(id: string): Promise<void> {
    return invoke("cancel_transfer", { id });
  },

  async setReceiveDir(path: string): Promise<void> {
    return invoke("set_receive_dir", { path });
  },

  async listTransferHistory(): Promise<HistoryEntry[]> {
    return invoke("list_transfer_history");
  },

  // Event listeners
  async listenIncoming(cb: (data: IncomingTransfer) => void): Promise<UnlistenFn> {
    return listen<IncomingTransfer>("transfer://incoming", (e) => cb(e.payload));
  },

  async listenTransferQueued(cb: (data: QueuedTransfer) => void): Promise<UnlistenFn> {
    return listen<QueuedTransfer>("transfer://queued", (e) => cb(e.payload));
  },

  async listenPeerUpsert(cb: (peer: Peer) => void): Promise<UnlistenFn> {
    return listen("discovery://peer-upsert", (e) => cb(e.payload as Peer));
  },

  async listenPeerExpired(cb: (id: string) => void): Promise<UnlistenFn> {
    return listen("discovery://peer-expired", (e) => cb(e.payload as string));
  },

  async listenPairingRequest(cb: (req: PairingRequest) => void): Promise<UnlistenFn> {
    return listen("pairing://request", (e) => cb(e.payload as PairingRequest));
  },

  async listenPairingOutgoing(cb: (data: PairingOutgoing) => void): Promise<UnlistenFn> {
    return listen("pairing://outgoing", (e) => cb(e.payload as PairingOutgoing));
  },

  async listenPairingResolved(cb: (data: PairingResolved) => void): Promise<UnlistenFn> {
    return listen("pairing://resolved", (e) => cb(e.payload as PairingResolved));
  },

  async listenProgress(cb: (data: ProgressUpdate) => void): Promise<UnlistenFn> {
    return listen<ProgressUpdate>("transfer://progress", (e) => cb(e.payload));
  },

  async listenCancelled(cb: (id: string) => void): Promise<UnlistenFn> {
    return listen<string>("transfer://cancelled", (e) => cb(e.payload));
  },

  async listenCompleted(cb: (id: string) => void): Promise<UnlistenFn> {
    return listen("transfer://completed", (e) => cb(e.payload as string));
  },

  async listenFailed(
    cb: (data: { transfer_id: string; error: string }) => void
  ): Promise<UnlistenFn> {
    return listen("transfer://failed", (e) =>
      cb(e.payload as { transfer_id: string; error: string })
    );
  },
};
