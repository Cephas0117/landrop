<script lang="ts">
  import { ipc } from "../../lib/ipc";
  import { toasts } from "../../lib/stores/toast.svelte";
  import { transfers } from "../../lib/stores/transfers.svelte";
  import { formatSize } from "../../lib/utils/format";

  let { directory }: { directory?: string } = $props();
  let pending = $derived(transfers.asList().find(t => t.status === "Pending"));
  let deciding = $state(false);

  async function decide(accepted: boolean) {
    if (!pending || deciding) return;
    deciding = true;
    try {
      // The backend emits queued, cancelled or failed for this exact request.
      await ipc.resolveIncoming(pending.id, accepted);
    } catch (error) {
      toasts.error("处理接收请求失败", String(error));
    } finally {
      deciding = false;
    }
  }
</script>

{#if pending}
  <div class="overlay" role="dialog" aria-modal="true" aria-label="接收文件">
    <div class="modal glass-card">
      <h2>接收文件</h2>
      <p><strong>{pending.peerName}</strong> 请求向你发送文件</p>
      <div class="summary">
        <strong>{pending.name}</strong>
        <p>{pending.progress.filesTotal} 个文件 · {formatSize(pending.progress.totalBytes)}</p>
      </div>
      {#if directory}<p>保存到 {directory}</p>{/if}
      <div class="actions">
        <button class="btn btn-danger" disabled={deciding} onclick={() => decide(false)}>拒绝</button>
        <button class="btn btn-primary" disabled={deciding} onclick={() => decide(true)}>接收</button>
      </div>
    </div>
  </div>
{/if}

<style>
  .overlay {
    position: fixed;
    inset: 0;
    z-index: 190;
    display: grid;
    place-items: center;
    background: rgba(6, 7, 20, 0.8);
    backdrop-filter: blur(12px);
  }

  .modal {
    width: 380px;
    max-height: 90vh;
    overflow: auto;
    overflow-wrap: anywhere;
    padding: 26px;
    display: grid;
    gap: 16px;
    font-size: 14px;
  }

  h2 { font-size: 18px; }
  p { color: rgba(241, 245, 249, 0.75); }

  .summary {
    display: grid;
    gap: 6px;
    border-radius: var(--radius-sm);
    background: var(--glass-bg);
    padding: 12px;
  }

  .actions { display: flex; gap: 12px; }
  button { flex: 1; justify-content: center; }
</style>
