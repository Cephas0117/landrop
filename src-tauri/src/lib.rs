use std::sync::Arc;

use landrop_discovery::DiscoveryEvent;
use landrop_state::transfer::{Transfer, TransferDirection, TransferStatus};
use landrop_transfer::{PairingEvent, TransferEventKind};
use serde::Serialize;
use tauri::{Emitter, Manager};
use uuid::Uuid;

mod commands;
mod dto;
mod events;
mod state;

use dto::PeerDto;

#[derive(Clone, Serialize)]
struct IncomingPayload {
    transfer_id: String,
    peer_id: String,
    peer_name: String,
    transfer_name: String,
    files_total: u32,
    total_bytes: u64,
}

#[derive(Clone, Serialize)]
struct QueuedPayload {
    transfer_id: String,
    peer_id: String,
    peer_name: String,
    transfer_name: String,
    direction: String,
    files_total: u32,
    total_bytes: u64,
}

#[derive(Clone, Serialize)]
struct ProgressPayload {
    transfer_id: String,
    bytes_sent: u64,
    total_bytes: u64,
    speed_bps: f64,
    eta_secs: f64,
    files_done: u32,
    files_total: u32,
}

#[derive(Clone, Serialize)]
struct FailedPayload {
    transfer_id: String,
    error: String,
}

#[derive(Clone, Serialize)]
struct PairingRequestEvent {
    peer_id: String,
    peer_name: String,
    peer_fingerprint: String,
    session_id: String,
    pin: String,
}

#[derive(Clone, Serialize)]
struct PairingResolvedEvent {
    session_id: String,
    accepted: bool,
}

fn notify_incoming(handle: &tauri::AppHandle) {
    if let Some(window) = handle.get_webview_window("main") {
        let _ = window.request_user_attention(Some(tauri::UserAttentionType::Informational));
    }
}

fn peer_name(services: &landrop_core::ServiceContainer, id: Uuid) -> String {
    services
        .discovery
        .get_peers()
        .into_iter()
        .find(|p| p.device_id == id)
        .map(|p| p.device_name)
        .unwrap_or_else(|| id.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_shell::init())
        .setup(|app| {
            let handle = app.handle().clone();
            // Prepare event bridges before the webview starts the listener.
            let init = tauri::async_runtime::block_on(state::init_app_state())?;
            let services = Arc::clone(&init.state.services);
            handle.manage(Arc::new(init.state));

            // Discovery event bridge
            let h = handle.clone();
            let ts = services.trust_store.clone();
            let mut drx = init.discovery_rx;
            tauri::async_runtime::spawn(async move {
                while let Some(event) = drx.recv().await {
                    match event {
                        DiscoveryEvent::PeerAdded(p) | DiscoveryEvent::PeerUpdated(p) => {
                            let dto = PeerDto::from_peer(p, &ts.read());
                            let _ = h.emit(events::PEER_UPSERT, dto);
                        }
                        DiscoveryEvent::PeerExpired(id) => {
                            let _ = h.emit(events::PEER_EXPIRED, id.to_string());
                        }
                    }
                }
            });

            // Transfer event bridge
            let h = handle.clone();
            let svc = services.clone();
            let mut trx = init.transfer_rx;
            tauri::async_runtime::spawn(async move {
                while let Some(event) = trx.recv().await {
                    let id = event.transfer_id;
                    let tid = id.to_string();
                    let state = &svc.app_state;
                    let finish = |status| {
                        if let Err(error) = state.complete_transfer(id, status) {
                            tracing::warn!("Cannot save transfer history: {error}");
                        }
                    };
                    match event.event {
                        TransferEventKind::IncomingRequest {
                            peer_id,
                            transfer_name,
                            files_total,
                            total_bytes,
                        } => {
                            let name = peer_name(&svc, peer_id);
                            state.add_transfer(Transfer::queued(
                                id,
                                peer_id,
                                name.clone(),
                                transfer_name.clone(),
                                TransferDirection::Receive,
                                files_total,
                                total_bytes,
                            ));
                            if h.emit(
                                events::TRANSFER_INCOMING,
                                IncomingPayload {
                                    transfer_id: tid,
                                    peer_id: peer_id.to_string(),
                                    peer_name: name,
                                    transfer_name,
                                    files_total,
                                    total_bytes,
                                },
                            )
                            .is_err()
                            {
                                svc.transfer.resolve_incoming(id, false);
                            } else {
                                notify_incoming(&h);
                            }
                        }
                        TransferEventKind::Queued {
                            peer_id,
                            peer_name: name,
                            transfer_name,
                            direction,
                            files_total,
                            total_bytes,
                        } => {
                            let (direction, name) = match direction {
                                landrop_transfer::TransferDirection::Receive => {
                                    (TransferDirection::Receive, peer_name(&svc, peer_id))
                                }
                                landrop_transfer::TransferDirection::Send => {
                                    (TransferDirection::Send, name)
                                }
                            };
                            state.add_transfer(Transfer::queued(
                                id,
                                peer_id,
                                name.clone(),
                                transfer_name.clone(),
                                direction.clone(),
                                files_total,
                                total_bytes,
                            ));
                            let _ = h.emit(
                                events::TRANSFER_QUEUED,
                                QueuedPayload {
                                    transfer_id: tid,
                                    peer_id: peer_id.to_string(),
                                    peer_name: name,
                                    transfer_name,
                                    direction: format!("{direction:?}"),
                                    files_total,
                                    total_bytes,
                                },
                            );
                        }
                        TransferEventKind::Progress(p) => {
                            state.update_transfer(id, |t| {
                                t.status = TransferStatus::Transferring;
                                t.progress = p.clone();
                            });
                            let _ = h.emit(
                                events::TRANSFER_PROGRESS,
                                ProgressPayload {
                                    transfer_id: tid,
                                    bytes_sent: p.bytes_sent,
                                    total_bytes: p.total_bytes,
                                    speed_bps: p.speed_bps,
                                    eta_secs: p.eta_secs,
                                    files_done: p.files_done,
                                    files_total: p.files_total,
                                },
                            );
                        }
                        TransferEventKind::Cancelled => {
                            finish(TransferStatus::Canceled);
                            let _ = h.emit(events::TRANSFER_CANCELLED, tid);
                        }
                        TransferEventKind::Completed => {
                            finish(TransferStatus::Completed);
                            let _ = h.emit(events::TRANSFER_COMPLETED, tid);
                        }
                        TransferEventKind::Failed(err) => {
                            finish(TransferStatus::Failed(err.clone()));
                            let _ = h.emit(
                                events::TRANSFER_FAILED,
                                FailedPayload {
                                    transfer_id: tid,
                                    error: err,
                                },
                            );
                        }
                    }
                }
            });

            // Pairing event bridge
            let h = handle.clone();
            let svc = services.clone();
            let mut prx = init.pairing_rx;
            tauri::async_runtime::spawn(async move {
                while let Some(event) = prx.recv().await {
                    match event {
                        PairingEvent::IncomingRequest {
                            peer_id,
                            session_id,
                            pin,
                            peer_fingerprint,
                        } => {
                            let peer_name = peer_name(&svc, peer_id);
                            notify_incoming(&h);
                            let _ = h.emit(
                                events::PAIRING_REQUEST,
                                PairingRequestEvent {
                                    peer_id: peer_id.to_string(),
                                    peer_name,
                                    peer_fingerprint,
                                    session_id: session_id.to_string(),
                                    pin,
                                },
                            );
                        }
                        PairingEvent::OutgoingResolved {
                            session_id,
                            accepted,
                        } => {
                            let _ = h.emit(
                                events::PAIRING_RESOLVED,
                                PairingResolvedEvent {
                                    session_id: session_id.to_string(),
                                    accepted,
                                },
                            );

                            // Refresh all peer states so UI reflects pairing result
                            if accepted {
                                for p in svc.discovery.get_peers() {
                                    let dto = PeerDto::from_peer(p, &svc.trust_store.read());
                                    let _ = h.emit(events::PEER_UPSERT, dto);
                                }
                            }
                        }
                    }
                }
            });

            tracing::info!("LANDrop initialized");
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_bootstrap,
            commands::discovery_start,
            commands::discovery_stop,
            commands::list_peers,
            commands::probe_manual_peer,
            commands::request_pair,
            commands::accept_pair,
            commands::reject_pair,
            commands::queue_send,
            commands::cancel_transfer,
            commands::resolve_incoming,
            commands::set_receive_dir,
            commands::list_transfer_history,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
