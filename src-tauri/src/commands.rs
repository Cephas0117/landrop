use std::sync::Arc;

use landrop_state::transfer::TransferStatus;
use serde::Serialize;
use std::net::{IpAddr, SocketAddr};
use tauri::{Emitter, State};
use uuid::Uuid;

use crate::dto::{AppInfoDto, PeerDto, TransferDto};
use crate::events;
use crate::state::TauriState;

type AppState<'a> = State<'a, Arc<TauriState>>;

#[derive(Clone, Serialize)]
struct PairingOutgoingEvent {
    peer_id: String,
    peer_name: String,
    session_id: String,
    pin: String,
}

#[tauri::command]
pub async fn app_bootstrap(state: AppState<'_>) -> Result<AppInfoDto, String> {
    let svc = &state.services;
    // The UI has installed its event listeners before calling app_bootstrap.
    // Binding here prevents an incoming request from disappearing on launch.
    state
        .listen_port
        .get_or_try_init(|| svc.transfer.listen())
        .await
        .map_err(|e| format!("无法在 TCP 7878 接收文件，请检查是否重复启动 LANDrop：{e}"))?;
    Ok(AppInfoDto {
        device_id: svc.identity.device_id.to_string(),
        device_name: svc.app_state.device_name.clone(),
        fingerprint: svc.identity.fingerprint.0.clone(),
        receive_dir: svc.app_state.receive_dir().to_string_lossy().to_string(),
    })
}

#[tauri::command]
pub async fn discovery_start(state: AppState<'_>) -> Result<(), String> {
    let port = *state.listen_port.get().ok_or("文件接收服务尚未启动")?;
    state
        .services
        .discovery
        .start(port)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn discovery_stop(state: AppState<'_>) -> Result<(), String> {
    state.services.discovery.stop().await;
    Ok(())
}

#[tauri::command]
pub async fn list_peers(state: AppState<'_>) -> Result<Vec<PeerDto>, String> {
    let peers = state.services.discovery.get_peers();
    let trust = state.services.trust_store.read();
    Ok(peers
        .into_iter()
        .map(|p| PeerDto::from_peer(p, &trust))
        .collect())
}

fn manual_address(input: &str) -> Result<SocketAddr, String> {
    let input = input.trim();
    let addr = input
        .parse::<SocketAddr>()
        .or_else(|_| input.parse::<IpAddr>().map(|ip| SocketAddr::new(ip, 7878)))
        .map_err(|_| "请输入 IP 地址，例如 192.168.1.20 或 192.168.1.20:7878")?;
    if addr.port() == 0 || addr.ip().is_unspecified() || addr.ip().is_multicast() {
        return Err("请输入有效的设备地址和端口".into());
    }
    Ok(addr)
}

#[tauri::command]
pub async fn probe_manual_peer(addr: String, state: AppState<'_>) -> Result<PeerDto, String> {
    let addr = manual_address(&addr)?;
    let svc = &state.services;
    let (id, name) = svc
        .transfer
        .probe_peer(addr)
        .await
        .map_err(|e| e.to_string())?;
    let peer = svc
        .discovery
        .register_manual(id, name, addr)
        .map_err(|e| e.to_string())?;
    let dto = PeerDto::from_peer(peer, &svc.trust_store.read());
    Ok(dto)
}

#[tauri::command]
pub async fn request_pair(
    peer_id: String,
    app_handle: tauri::AppHandle,
    state: AppState<'_>,
) -> Result<(), String> {
    let peer_uuid = Uuid::parse_str(&peer_id).map_err(|e| e.to_string())?;

    let peers = state.services.discovery.get_peers();
    let peer = peers
        .iter()
        .find(|p| p.device_id == peer_uuid)
        .ok_or_else(|| "目标设备已离线，请重新选择或手动添加".to_string())?
        .clone();

    let (session_id, pin) = state
        .services
        .transfer
        .initiate_pairing(peer.addr, peer_uuid)
        .await
        .map_err(|e| e.to_string())?;

    let _ = app_handle.emit(
        events::PAIRING_OUTGOING,
        PairingOutgoingEvent {
            peer_id: peer.device_id.to_string(),
            peer_name: peer.device_name,
            session_id: session_id.to_string(),
            pin,
        },
    );

    Ok(())
}

#[tauri::command]
pub async fn accept_pair(session_id: String, state: AppState<'_>) -> Result<(), String> {
    let session_uuid = Uuid::parse_str(&session_id).map_err(|e| e.to_string())?;
    state
        .services
        .transfer
        .resolve_pairing(session_uuid, true)
        .then_some(())
        .ok_or_else(|| "配对请求已失效".into())
}

#[tauri::command]
pub async fn reject_pair(session_id: String, state: AppState<'_>) -> Result<(), String> {
    let session_uuid = Uuid::parse_str(&session_id).map_err(|e| e.to_string())?;
    state
        .services
        .transfer
        .resolve_pairing(session_uuid, false)
        .then_some(())
        .ok_or_else(|| "配对请求已失效".into())
}

#[tauri::command]
pub async fn queue_send(
    peer_id: String,
    paths: Vec<String>,
    state: AppState<'_>,
) -> Result<String, String> {
    let peer_uuid = Uuid::parse_str(&peer_id).map_err(|e| e.to_string())?;
    let path_bufs: Vec<std::path::PathBuf> = paths.iter().map(|p| p.into()).collect();

    let peers = state.services.discovery.get_peers();
    let peer = peers
        .iter()
        .find(|p| p.device_id == peer_uuid)
        .ok_or_else(|| "目标设备已离线，请重新选择或手动添加".to_string())?
        .clone();

    let transfer_id = state
        .services
        .transfer
        .send(peer.addr, peer_uuid, peer.device_name, path_bufs)
        .await
        .map_err(|e| e.to_string())?;

    Ok(transfer_id.to_string())
}

#[tauri::command]
pub async fn cancel_transfer(id: String, state: AppState<'_>) -> Result<(), String> {
    let uuid = Uuid::parse_str(&id).map_err(|e| e.to_string())?;
    state
        .services
        .transfer
        .cancel(uuid)
        .then_some(())
        .ok_or_else(|| "传输已结束或已取消".into())
}

#[tauri::command]
pub async fn resolve_incoming(
    id: String,
    accepted: bool,
    state: AppState<'_>,
) -> Result<(), String> {
    let uuid = Uuid::parse_str(&id).map_err(|e| e.to_string())?;
    state
        .services
        .transfer
        .resolve_incoming(uuid, accepted)
        .then_some(())
        .ok_or_else(|| "接收请求已失效".into())
}

#[tauri::command]
pub async fn set_receive_dir(path: String, state: AppState<'_>) -> Result<(), String> {
    state
        .services
        .app_state
        .set_receive_dir(path.into())
        .map_err(|e| e.to_string())?;
    state
        .services
        .transfer
        .set_receive_dir(state.services.app_state.receive_dir());
    Ok(())
}

#[tauri::command]
pub async fn list_transfer_history(state: AppState<'_>) -> Result<Vec<TransferDto>, String> {
    let history = state.services.app_state.get_history();
    Ok(history
        .into_iter()
        .map(|t| TransferDto {
            id: t.id.to_string(),
            peer_id: t.peer_id.to_string(),
            peer_name: t.peer_name,
            direction: format!("{:?}", t.direction),
            transfer_name: t.transfer_name,
            status: match &t.status {
                TransferStatus::Failed(_) => "Failed".into(),
                s => format!("{s:?}"),
            },
            error: match t.status {
                TransferStatus::Failed(reason) => Some(reason),
                _ => None,
            },
            bytes_sent: t.progress.bytes_sent,
            total_bytes: t.progress.total_bytes,
            speed_bps: t.progress.speed_bps,
            eta_secs: t.progress.eta_secs,
            files_done: t.progress.files_done,
            files_total: t.progress.files_total,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::manual_address;

    #[test]
    fn accepts_ip_and_optional_port_but_not_invalid_targets() {
        assert_eq!(manual_address(" 192.168.1.20 ").unwrap().port(), 7878);
        assert_eq!(manual_address("192.168.1.20:9000").unwrap().port(), 9000);
        for s in ["", "not-an-ip", "0.0.0.0", "192.168.1.20:0", "224.0.0.1"] {
            assert!(manual_address(s).is_err(), "{s}");
        }
    }
}
