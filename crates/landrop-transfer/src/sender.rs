use std::path::PathBuf;
use std::time::Instant;

use anyhow::{ensure, Context, Result};
use landrop_fs::ManifestBuilder;
use landrop_protocol::{
    codec::FrameCodec, Chunk, Done, FileDecision, Manifest, TransferStats, WireMessage,
};
use landrop_state::transfer::TransferProgress;
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, BufReader};
use tokio::sync::mpsc;
use tokio_rustls::client::TlsStream;
use tokio_util::codec::Framed;
use uuid::Uuid;

use crate::{
    ewma::EwmaTracker, read_message, read_with_timeout, send_message, CONFIRM_TIMEOUT, IO_TIMEOUT,
};

const CHUNK_SIZE: usize = 256 * 1024;
const ACK_EVERY: u32 = 4;

pub struct Sender;

impl Sender {
    pub async fn run<T: AsyncRead + AsyncWrite + Unpin>(
        stream: TlsStream<T>,
        paths: Vec<PathBuf>,
        _transfer_id: Uuid,
        progress_tx: mpsc::Sender<TransferProgress>,
        mut cancel_rx: mpsc::Receiver<()>,
    ) -> Result<()> {
        let (manifest, sources) = ManifestBuilder::build_with_sources(&paths)?;
        tokio::select! {
            biased;
            Some(()) = cancel_rx.recv() => anyhow::bail!("transfer canceled"),
            result = Self::transfer(stream, sources, manifest, progress_tx) => result,
        }
    }

    pub(crate) async fn transfer<T: AsyncRead + AsyncWrite + Unpin>(
        stream: TlsStream<T>,
        sources: Vec<PathBuf>,
        manifest: Manifest,
        progress_tx: mpsc::Sender<TransferProgress>,
    ) -> Result<()> {
        let session_id = manifest.session_id;
        let total_bytes = manifest.total_bytes;
        let files_total = manifest.files.iter().filter(|f| !f.is_dir).count() as u32;
        let mut framed = Framed::new(stream, FrameCodec);
        send_message(&mut framed, WireMessage::Manifest(manifest.clone())).await?;

        // The receiver can spend up to two minutes confirming, then prepare the directory.
        let ack = match read_with_timeout(&mut framed, "ManifestAck", CONFIRM_TIMEOUT + IO_TIMEOUT)
            .await?
        {
            WireMessage::Reject {
                session_id: id,
                reason,
            } if id == session_id => {
                anyhow::bail!("对方拒绝接收：{reason}");
            }
            WireMessage::ManifestAck(a) => a,
            _ => anyhow::bail!("expected ManifestAck"),
        };
        ensure!(ack.session_id == session_id, "ManifestAck session mismatch");
        ensure!(
            ack.files.len() == manifest.files.len(),
            "ManifestAck file count mismatch"
        );
        for (entry, file_ack) in manifest.files.iter().zip(&ack.files) {
            ensure!(
                entry.file_id == file_ack.file_id,
                "ManifestAck file order mismatch"
            );
        }

        let mut bytes_sent = 0u64;
        let mut files_done = 0u32;
        let mut ewma = EwmaTracker::new();
        let started = Instant::now();

        ensure!(
            sources.len() == manifest.files.len(),
            "source count mismatch"
        );
        for ((entry, file_ack), src_path) in manifest.files.iter().zip(&ack.files).zip(sources) {
            if entry.is_dir {
                continue;
            }
            // No content digest is negotiated. A size-only skip or resume
            // could silently combine different files or lose the new file.
            ensure!(
                file_ack.decision == FileDecision::Send,
                "接收端不支持安全重传，请更新对方应用"
            );
            let file = File::open(&src_path).await?;
            ensure!(
                file.metadata().await?.len() == entry.size,
                "source file size changed"
            );
            let mut reader = BufReader::new(file);
            let mut offset = 0u64;
            let mut seq = 0u32;
            let mut buf = vec![0u8; CHUNK_SIZE];

            while offset < entry.size {
                let n = (entry.size - offset).min(CHUNK_SIZE as u64) as usize;
                reader
                    .read_exact(&mut buf[..n])
                    .await
                    .context("source file changed during transfer")?;
                send_message(
                    &mut framed,
                    WireMessage::Chunk(Chunk {
                        session_id,
                        file_id: entry.file_id,
                        seq,
                        offset,
                        data: buf[..n].to_vec(),
                        eof: false,
                    }),
                )
                .await?;
                offset += n as u64;
                bytes_sent += n as u64;
                if (seq + 1) % ACK_EVERY == 0 {
                    expect_chunk_ack(&mut framed, session_id, entry.file_id, seq, offset).await?;
                }
                seq += 1;
                let speed = ewma.update(bytes_sent);
                // Keep a slot for final progress, even if the UI is not draining.
                if progress_tx.capacity() > 1 {
                    let _ = progress_tx.try_send(TransferProgress {
                        bytes_sent,
                        total_bytes,
                        speed_bps: speed,
                        eta_secs: if speed > 0.0 {
                            total_bytes.saturating_sub(bytes_sent) as f64 / speed
                        } else {
                            0.0
                        },
                        files_done,
                        files_total,
                    });
                }
            }

            send_message(
                &mut framed,
                WireMessage::Chunk(Chunk {
                    session_id,
                    file_id: entry.file_id,
                    seq,
                    offset: entry.size,
                    data: vec![],
                    eof: true,
                }),
            )
            .await?;
            // Every EOF has its own acknowledgement, including empty files and
            // files ending exactly on a four-chunk boundary.
            expect_chunk_ack(&mut framed, session_id, entry.file_id, seq, offset).await?;
            files_done += 1;
        }

        send_message(
            &mut framed,
            WireMessage::Done(Done {
                session_id,
                stats: TransferStats {
                    total_bytes,
                    transferred_bytes: bytes_sent,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    files_total,
                    files_completed: files_done,
                    files_failed: 0,
                },
            }),
        )
        .await?;
        match read_message(&mut framed, "DoneAck").await? {
            WireMessage::DoneAck(ack) => {
                ensure!(ack.session_id == session_id, "DoneAck session mismatch");
                ensure!(
                    ack.success
                        && ack.failed_files.is_empty()
                        && ack.stats.files_failed == 0
                        && ack.stats.files_completed == files_total
                        && ack.stats.files_total == files_total
                        && ack.stats.total_bytes == total_bytes
                        && ack.stats.transferred_bytes == total_bytes,
                    "receiver failed to save all files"
                );
            }
            _ => anyhow::bail!("expected DoneAck"),
        }
        let _ = progress_tx.try_send(TransferProgress {
            bytes_sent: total_bytes,
            total_bytes,
            speed_bps: 0.0,
            eta_secs: 0.0,
            files_done,
            files_total,
        });
        Ok(())
    }
}

async fn expect_chunk_ack<T: AsyncRead + AsyncWrite + Unpin>(
    framed: &mut Framed<T, FrameCodec>,
    session_id: Uuid,
    file_id: Uuid,
    seq: u32,
    committed_bytes: u64,
) -> Result<()> {
    match read_message(framed, "ChunkAck").await? {
        WireMessage::ChunkAck(ack) => ensure!(
            ack.session_id == session_id
                && ack.file_id == file_id
                && ack.seq == seq
                && ack.committed_bytes == committed_bytes,
            "ChunkAck does not match the sent chunk"
        ),
        _ => anyhow::bail!("expected ChunkAck"),
    }
    Ok(())
}
