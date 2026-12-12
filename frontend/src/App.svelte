<script lang="ts">
  import { onMount, onDestroy } from "svelte";
  import { open } from "@tauri-apps/plugin-dialog";
  import { ipc, type AppInfo, type PairingRequest, type PairingOutgoing as Outgoing } from "./lib/ipc";
  import { devices, type Peer } from "./lib/stores/devices.svelte";
  import { transfers } from "./lib/stores/transfers.svelte";
  import { toasts } from "./lib/stores/toast.svelte";

  import Radar from "./components/discovery/Radar.svelte";
  import DeviceCard from "./components/discovery/DeviceCard.svelte";
  import IncomingTransfer from "./components/transfer/IncomingTransfer.svelte";
  import TransferList from "./components/transfer/TransferList.svelte";
  import HistoryPanel from "./components/transfer/HistoryPanel.svelte";
  import DragDropZone from "./components/transfer/DragDropZone.svelte";
  import PinOverlay from "./components/pairing/PinOverlay.svelte";
  import PairingOutgoing from "./components/pairing/PairingOutgoing.svelte";
  import ToastStack from "./components/common/ToastStack.svelte";

  let appInfo = $state<AppInfo | null>(null);
  let startupError = $state("");
  let requests = $state<PairingRequest[]>([]);
  let outgoing = $state<Outgoing | null>(null);
  let hiddenPair = $state("");
  let selectedId = $state<string | null>(null);
  let selectedPeer = $derived(selectedId ? devices.peers.get(selectedId) ?? null : null);
  let manualAddress = $state("");
  let probing = $state(false);
  let sending = $state(false);
  let peerList = $derived(devices.asList());
  let booting = $state(true);
  let showSettings = $state(false);

  const unlisteners: Array<() => void> = [];
  let disposed = false;

  async function register(subscription: Promise<() => void>) {
    const stop = await subscription;
    if (disposed) stop();
    else unlisteners.push(stop);
  }

  async function startServices() {
    booting = true;
    startupError = "";
    try {
      appInfo = await ipc.appBootstrap();
      try {
        transfers.restore(await ipc.listTransferHistory());
      } catch (error) {
        toasts.warn("读取传输记录失败", String(error));
      }
      try {
        await ipc.discoveryStart();
        toasts.success("LANDrop 已就绪", appInfo.device_name);
      } catch (error) {
        toasts.warn("自动发现不可用，请手动添加设备", String(error));
      }
      for (const peer of await ipc.listPeers()) devices.addOrUpdate(peer);
    } catch (error) {
      startupError = String(error);
    } finally {
      booting = false;
    }
  }

  onMount(async () => {
    try {
      await Promise.all([
        ipc.listenPairingRequest((data) => requests.push(data)),
        ipc.listenPairingOutgoing((data) => outgoing = data),
        ipc.listenPairingResolved(({ session_id, accepted }) => {
          const peer = outgoing?.session_id === session_id
            ? outgoing : requests.find((r) => r.session_id === session_id);
          if (outgoing?.session_id === session_id) outgoing = null;
          requests = requests.filter((r) => r.session_id !== session_id);
          if (!peer) return;
          if (accepted) toasts.success("配对成功", peer.peer_name);
          else toasts.warn("配对未完成", "请求已被拒绝、过期或连接中断");
        }),
        ipc.listenPeerUpsert((peer) => {
          const isNew = !devices.peers.has(peer.id);
          devices.addOrUpdate(peer);
          if (isNew) toasts.info(`发现 ${peer.name}`, peer.addr);
        }),
        ipc.listenPeerExpired((id) => {
          const peer = devices.peers.get(id);
          if (peer) toasts.warn(`${peer.name} 已离线`);
          devices.remove(id);
          if (selectedId === id) selectedId = null;
        }),
        ipc.listenIncoming((data) => transfers.start(data)),
        ipc.listenTransferQueued((data) => {
          transfers.start(data, data.direction === "Receive" ? appInfo?.receive_dir : undefined);
          const action = data.direction === "Send"
            ? `等待 ${data.peer_name} 确认接收`
            : `正在接收来自 ${data.peer_name} 的文件`;
          toasts.info(action, data.transfer_name);
        }),
        ipc.listenProgress((data) => transfers.updateProgress(data)),
        ipc.listenCompleted((id) => {
          if (transfers.finish(id, "Completed")) {
            const t = transfers.map.get(id);
            if (t?.directory) toasts.success("文件已接收", `保存到 ${t.directory}`);
            else toasts.success("传输完成", t?.name);
          }
        }),
        ipc.listenCancelled((id) => {
          if (transfers.finish(id, "Canceled")) {
            toasts.info("传输已取消", transfers.map.get(id)?.name);
          }
        }),
        ipc.listenFailed(({ transfer_id, error }) => {
          if (transfers.finish(transfer_id, "Failed", error)) {
            toasts.error("传输失败", error);
          }
        }),
      ].map(register));
      if (disposed) return;

      await startServices();
    } catch (e) {
      startupError = String(e);
      booting = false;
    }
  });

  onDestroy(() => {
    disposed = true;
    for (const fn of unlisteners) fn();
    void ipc.discoveryStop().catch(console.error);
  });

  function selectPeer(peer: Peer) {
    selectedId = selectedId === peer.id ? null : peer.id;
  }

  async function addPeer(event: SubmitEvent) {
    event.preventDefault();
    const addr = manualAddress.trim();
    if (!addr || probing) return;
    probing = true;
    try {
      const peer = await ipc.probeManualPeer(addr);
      devices.addOrUpdate(peer);
      selectedId = peer.id;
      manualAddress = "";
    } catch (error) {
      toasts.error("添加设备失败", String(error));
    } finally {
      probing = false;
    }
  }

  async function sendFiles(directory: boolean) {
    if (selectedPeer?.state !== "Paired" || sending) return;
    const target = selectedPeer;
    sending = true;
    try {
      const result = await open({ multiple: true, directory });
      if (!result) return;
      const paths = Array.isArray(result) ? result : [result];
      if (paths.length === 0) return;
      if (selectedPeer?.id !== target.id || selectedPeer.state !== "Paired") {
        toasts.warn("目标设备已变更，请重新选择设备");
        return;
      }
      await ipc.queueSend(target.id, paths);
    } catch (e) {
      toasts.error("发送失败", String(e));
    } finally {
      sending = false;
    }
  }

  async function changeReceiveDir() {
    try {
      const result = await open({ directory: true, multiple: false });
      if (!result || Array.isArray(result)) return;
      await ipc.setReceiveDir(result);
      if (appInfo) appInfo = { ...appInfo, receive_dir: result };
      toasts.success("接收目录已更新");
    } catch (e) {
      toasts.error("更新目录失败", String(e));
    }
  }
</script>

<!-- Boot splash -->
{#if booting}
  <div class="boot-screen">
    <div class="boot-card">
      <div class="spinner"></div>
      <span class="boot-label">正在启动 LANDrop…</span>
    </div>
  </div>
{/if}

<div class="app-shell" class:hidden={booting}>
  <!-- Left panel: discovery -->
  <aside class="panel panel-left">
    <header class="panel-header">
      <div class="brand">
        <span class="brand-dot"></span>
        LANDrop
      </div>
      <div class="header-right">
        {#if appInfo}
          <span class="device-name">{appInfo.device_name}</span>
        {/if}
        <button
          class="icon-btn"
          class:active={showSettings}
          onclick={() => (showSettings = !showSettings)}
          aria-label="设置"
          title="设置"
        >⚙</button>
      </div>
    </header>

    {#if showSettings}
      <div class="settings-drawer">
        <div class="settings-row">
          <span class="settings-label">接收目录</span>
          <button class="settings-path-btn" onclick={changeReceiveDir} title="点击更改">
            <span class="settings-path">{appInfo?.receive_dir ?? "—"}</span>
            <span class="settings-change-hint">更改…</span>
          </button>
        </div>
        {#if appInfo}
          <div class="settings-row">
            <span class="settings-label">设备指纹</span>
            <span class="settings-mono">{appInfo.fingerprint.slice(0, 20)}…</span>
          </div>
        {/if}
      </div>
    {/if}

    <Radar onSelect={selectPeer} />

    <form class="add-peer" onsubmit={addPeer}>
      <input
        type="text"
        aria-label="设备 IP 地址"
        placeholder="IP 地址或 IP:端口"
        bind:value={manualAddress}
        disabled={probing || !!startupError}
        spellcheck="false"
        required
      />
      <button class="send-btn" disabled={probing || !!startupError || !manualAddress.trim()}>
        {probing ? "连接中…" : "添加设备"}
      </button>
    </form>

    <div class="device-list">
      {#if peerList.length === 0}
        <div class="empty-state">
          <div class="empty-icon">📡</div>
          <p class="empty-title">暂未发现设备</p>
          <ol class="empty-steps">
            <li>确保所有设备已连接到同一 Wi-Fi</li>
            <li>在对方设备上打开 LANDrop</li>
            <li>设备将自动出现在这里</li>
          </ol>
        </div>
      {:else}
        {#each peerList as peer (peer.id)}
          <DeviceCard
            {peer}
            selected={selectedPeer?.id === peer.id}
            onSelect={selectPeer}
          />
        {/each}
      {/if}
    </div>
  </aside>

  <!-- Right panel: transfers -->
  <main class="panel panel-right">
    <header class="panel-header">
      <span class="panel-title">传输</span>
      <div class="header-right">
        {#if selectedPeer?.state === "Paired"}
          <span class="selected-hint" title={selectedPeer.name}>
            发送至 <strong>{selectedPeer.name}</strong>
          </span>
          <button class="send-btn" disabled={sending} onclick={() => sendFiles(false)}>发送文件</button>
          <button class="send-btn" disabled={sending} onclick={() => sendFiles(true)}>发送文件夹</button>
        {:else if selectedPeer}
          <span class="selected-hint">请先点击左侧设备的「配对」按钮</span>
        {:else}
          <span class="selected-hint muted">请先选择设备</span>
        {/if}
      </div>
    </header>

    {#if startupError}
      <div class="empty-state center" role="alert">
        <p class="empty-title">启动失败</p>
        <p>{startupError}</p>
        <button class="send-btn" onclick={() => window.location.reload()}>重新启动</button>
      </div>
    {:else if !selectedPeer && transfers.asList().length === 0}
      <div class="empty-state center">
        <div class="empty-icon large">💻</div>
        <p class="empty-title">准备就绪</p>
        <ol class="empty-steps">
          <li>从左侧面板选择一台设备</li>
          <li>拖放文件到此窗口，<br>或点击 <strong>发送文件</strong></li>
          <li>在对方设备上确认接收</li>
        </ol>
      </div>
    {:else}
      <TransferList peerSelected={selectedPeer?.state === "Paired"} />
      <HistoryPanel />
    {/if}
  </main>

  <!-- Global overlays -->
  <DragDropZone {selectedPeer} />
  <IncomingTransfer directory={appInfo?.receive_dir} />
  {#if requests.length}
    {#key requests[0].session_id}
      <PinOverlay request={requests[0]} />
    {/key}
  {:else if outgoing && hiddenPair !== outgoing.session_id}
    <PairingOutgoing {outgoing} hide={() => hiddenPair = outgoing?.session_id ?? ""} />
  {/if}
</div>

<!-- Toast notifications -->
<ToastStack />

<style>
  .app-shell {
    display: flex;
    height: 100vh;
    overflow: hidden;
    transition: opacity 0.2s;
  }

  .app-shell.hidden {
    opacity: 0;
    pointer-events: none;
  }

  /* Boot splash */
  .boot-screen {
    position: fixed;
    inset: 0;
    z-index: 10000;
    display: flex;
    align-items: center;
    justify-content: center;
    background: var(--bg-dark, #06071a);
  }

  .boot-card {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 20px;
  }

  .spinner {
    width: 36px;
    height: 36px;
    border-radius: 50%;
    border: 3px solid rgba(99, 102, 241, 0.2);
    border-top-color: var(--accent, #6366f1);
    animation: spin 0.8s linear infinite;
  }

  @keyframes spin {
    to { transform: rotate(360deg); }
  }

  .boot-label {
    font-size: 14px;
    color: rgba(241, 245, 249, 0.45);
    letter-spacing: 0.02em;
  }

  /* Layout */
  .panel {
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .panel-left {
    width: 40%;
    min-width: 280px;
    border-right: 1px solid var(--glass-border);
    background: rgba(255, 255, 255, 0.02);
  }

  .panel-right {
    flex: 1;
    padding: 0 16px 16px;
    gap: 12px;
  }

  .panel-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 14px 16px;
    border-bottom: 1px solid var(--glass-border);
    flex-shrink: 0;
    gap: 8px;
  }

  .header-right {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  /* Brand */
  .brand {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 16px;
    font-weight: 700;
    color: rgba(241, 245, 249, 0.95);
    letter-spacing: -0.02em;
    flex-shrink: 0;
  }

  .brand-dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--accent);
    box-shadow: 0 0 8px var(--accent);
    flex-shrink: 0;
  }

  .device-name {
    font-size: 11px;
    color: rgba(241, 245, 249, 0.35);
    font-family: ui-monospace, monospace;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 120px;
  }

  /* Settings icon button */
  .icon-btn {
    flex-shrink: 0;
    background: none;
    border: none;
    color: rgba(241, 245, 249, 0.35);
    font-size: 14px;
    cursor: pointer;
    padding: 4px 6px;
    border-radius: 6px;
    transition: color 0.15s, background 0.15s;
    line-height: 1;
  }

  .icon-btn:hover,
  .icon-btn.active {
    color: rgba(241, 245, 249, 0.8);
    background: rgba(255, 255, 255, 0.08);
  }

  /* Settings drawer */
  .settings-drawer {
    border-bottom: 1px solid var(--glass-border);
    background: rgba(255, 255, 255, 0.025);
    padding: 10px 16px;
    display: flex;
    flex-direction: column;
    gap: 8px;
    flex-shrink: 0;
    animation: slideDown 0.15s ease forwards;
  }

  @keyframes slideDown {
    from { opacity: 0; transform: translateY(-6px); }
    to   { opacity: 1; transform: translateY(0); }
  }

  .settings-row {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 12px;
  }

  .settings-label {
    color: rgba(241, 245, 249, 0.4);
    flex-shrink: 0;
    min-width: 80px;
  }

  .settings-path-btn {
    display: flex;
    align-items: center;
    gap: 8px;
    background: none;
    border: none;
    cursor: pointer;
    padding: 4px 8px;
    border-radius: 6px;
    border: 1px solid rgba(255, 255, 255, 0.08);
    transition: border-color 0.15s;
    min-width: 0;
    flex: 1;
  }

  .settings-path-btn:hover {
    border-color: rgba(99, 102, 241, 0.4);
  }

  .settings-path {
    flex: 1;
    font-size: 11px;
    font-family: ui-monospace, monospace;
    color: rgba(241, 245, 249, 0.55);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    text-align: left;
  }

  .settings-change-hint {
    font-size: 11px;
    color: var(--accent);
    flex-shrink: 0;
    opacity: 0.7;
  }

  .settings-mono {
    font-size: 11px;
    font-family: ui-monospace, monospace;
    color: rgba(241, 245, 249, 0.3);
    letter-spacing: 0.03em;
  }

  /* Device list */
  .device-list {
    flex: 1;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 8px;
  }

  /* Empty states */
  .empty-state {
    display: flex;
    flex-direction: column;
    align-items: center;
    padding: 28px 20px;
    gap: 8px;
    text-align: center;
  }

  .empty-state.center {
    flex: 1;
    justify-content: center;
  }

  .empty-icon {
    font-size: 32px;
    margin-bottom: 4px;
    opacity: 0.6;
  }

  .empty-icon.large {
    font-size: 48px;
  }

  .empty-title {
    font-size: 14px;
    font-weight: 600;
    color: rgba(241, 245, 249, 0.6);
    margin: 0;
  }

  .empty-steps {
    font-size: 12px;
    color: rgba(241, 245, 249, 0.35);
    line-height: 1.7;
    text-align: left;
    padding-left: 20px;
    margin: 4px 0 0;
  }

  .empty-steps li {
    margin-bottom: 2px;
  }

  .add-peer {
    display: flex;
    gap: 8px;
    padding: 8px 12px;
  }

  .add-peer input {
    flex: 1;
    min-width: 0;
    padding: 6px 10px;
    color: inherit;
    border: 1px solid var(--glass-border);
    border-radius: var(--radius-sm);
    background: var(--glass-bg);
    font-size: 12px;
  }

  .send-btn:disabled {
    opacity: 0.5;
    cursor: default;
  }

  /* Panel right */
  .panel-title {
    font-size: 14px;
    font-weight: 600;
    color: rgba(241, 245, 249, 0.8);
    flex-shrink: 0;
  }

  .selected-hint {
    font-size: 12px;
    color: rgba(99, 102, 241, 0.8);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .selected-hint.muted {
    color: rgba(241, 245, 249, 0.25);
  }

  /* Send files button */
  .send-btn {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 14px;
    background: rgba(99, 102, 241, 0.2);
    border: 1px solid rgba(99, 102, 241, 0.4);
    border-radius: 8px;
    color: rgba(241, 245, 249, 0.9);
    font-size: 12px;
    font-weight: 500;
    cursor: pointer;
    transition: background 0.15s, border-color 0.15s;
    flex-shrink: 0;
  }

  .send-btn:hover {
    background: rgba(99, 102, 241, 0.35);
    border-color: rgba(99, 102, 241, 0.65);
  }

  .send-btn:active {
    background: rgba(99, 102, 241, 0.45);
  }
</style>
