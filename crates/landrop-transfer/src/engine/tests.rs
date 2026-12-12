use super::*;
use landrop_protocol::FileEntry;
use tokio::io::{duplex, DuplexStream};

struct Device {
    engine: TransferEngine,
    transfers: mpsc::UnboundedReceiver<TransferEvent>,
    pairings: mpsc::UnboundedReceiver<PairingEvent>,
    dir: tempfile::TempDir,
}

impl Device {
    fn new(name: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustStore::load_from(dir.path().join("trust.json")).unwrap();
        let (mut engine, transfers, pairings) = TransferEngine::new(
            Arc::new(DeviceIdentity::generate().unwrap()),
            Arc::new(RwLock::new(store)),
            dir.path().join("received"),
        );
        engine.set_device_name(name.into());
        Self {
            engine,
            transfers,
            pairings,
            dir,
        }
    }

    async fn connect_to(&self, peer: &Self) -> tokio_rustls::client::TlsStream<DuplexStream> {
        let acceptor = TlsAcceptor::from(peer.engine.identity.server_config().unwrap());
        let verifier = TofuVerifier::new(self.engine.trust_store.clone());
        let connector = TlsConnector::from(self.engine.identity.client_config(verifier).unwrap());
        let (server_io, client_io) = duplex(64 * 1024);
        let (server, client) = tokio::try_join!(
            acceptor.accept(server_io),
            connector.connect("landrop".try_into().unwrap(), client_io)
        )
        .unwrap();
        check_protocol(client.get_ref().1).unwrap();
        let receiver = peer.engine.clone();
        tokio::spawn(async move {
            let _ = receiver
                .handle_connection(Framed::new(server, FrameCodec))
                .await;
        });
        client
    }

    async fn offer(
        &self,
        peer: &Self,
    ) -> Framed<tokio_rustls::client::TlsStream<DuplexStream>, FrameCodec> {
        let mut framed = Framed::new(self.connect_to(peer).await, FrameCodec);
        send_message(
            &mut framed,
            WireMessage::Manifest(Manifest {
                session_id: Uuid::new_v4(),
                transfer_name: "sample.txt".into(),
                files: vec![FileEntry {
                    file_id: Uuid::new_v4(),
                    relative_path: "sample.txt".into(),
                    size: 7,
                    is_dir: false,
                }],
                total_bytes: 7,
            }),
        )
        .await
        .unwrap();
        framed
    }
}

#[tokio::test]
async fn probe_and_pair_with_matching_tls_derived_pin_then_deliver_after_consent() {
    timeout(Duration::from_secs(8), async {
        let mut alice = Device::new("Alice");
        let mut bob = Device::new("Bob");
        let bob_id = bob.engine.identity.device_id;
        let alice_id = alice.engine.identity.device_id;
        let stream = alice.connect_to(&bob).await;
        assert_eq!(alice.engine.probe_on(stream).await.unwrap(), (bob_id, "Bob".into()));

        let mut unauth = alice.offer(&bob).await;
        assert!(matches!(unauth.next().await, Some(Ok(WireMessage::Reject { .. }))));
        assert!(bob.transfers.try_recv().is_err());
        assert!(!bob.dir.path().join("received").exists());

        for accept in [false, true] {
            let stream = alice.connect_to(&bob).await;
            let (id, local_pin) = alice.engine.pair_on(stream, bob_id).await.unwrap();
            let PairingEvent::IncomingRequest { peer_id, session_id, pin, .. } = bob.pairings.recv().await.unwrap() else {
                panic!("expected pairing request");
            };
            assert_eq!(peer_id, alice_id);
            assert_eq!(id, session_id);
            assert_eq!(pin, local_pin);
            assert_eq!(pin.len(), 6);
            assert!(bob.engine.resolve_pairing(id, accept));
            for event in [&mut alice.pairings, &mut bob.pairings] {
                assert!(matches!(event.recv().await, Some(PairingEvent::OutgoingResolved { accepted, .. }) if accepted == accept));
            }
            assert_eq!(alice.engine.trust_store.read().contains(bob_id), accept);
            assert_eq!(bob.engine.trust_store.read().contains(alice_id), accept);
        }

        let path = alice.dir.path().join("sample.txt");
        std::fs::write(&path, b"payload").unwrap();
        let client = alice.connect_to(&bob).await;
        let (progress, _rx) = mpsc::channel(1);
        let (_cancel, cancel_rx) = mpsc::channel(1);
        let send = tokio::spawn(Sender::run(client, vec![path], Uuid::new_v4(), progress, cancel_rx));
        let offer = bob.transfers.recv().await.unwrap();
        assert!(matches!(offer.event, TransferEventKind::IncomingRequest { peer_id, total_bytes: 7, .. } if peer_id == alice_id));
        assert!(!bob.dir.path().join("received").exists());
        let target = bob.dir.path().join("changed");
        bob.engine.set_receive_dir(target.clone());
        assert!(bob.engine.resolve_incoming(offer.transfer_id, true));
        send.await.unwrap().unwrap();
        assert!(matches!(bob.transfers.recv().await.unwrap().event, TransferEventKind::Queued { .. }));
        loop {
            let event = bob.transfers.recv().await.unwrap();
            assert_eq!(event.transfer_id, offer.transfer_id);
            match event.event {
                TransferEventKind::Progress(_) => continue,
                TransferEventKind::Completed => break,
                _ => panic!("transfer failed"),
            }
        }
        assert_eq!(std::fs::read(target.join("sample.txt")).unwrap(), b"payload");
        assert!(!bob.engine.cancel(offer.transfer_id));
    }).await.unwrap();
}

#[tokio::test]
async fn decline_disconnect_and_cancel_clear_outstanding_receive_requests() {
    timeout(Duration::from_secs(5), async {
        let alice = Device::new("Alice");
        let mut bob = Device::new("Bob");
        bob.engine
            .trust_store
            .write()
            .add_peer(
                alice.engine.identity.device_id,
                alice.engine.identity.fingerprint.0.clone(),
            )
            .unwrap();

        let mut declined = alice.offer(&bob).await;
        let id = bob.transfers.recv().await.unwrap().transfer_id;
        assert!(bob.engine.resolve_incoming(id, false));
        assert!(matches!(
            declined.next().await,
            Some(Ok(WireMessage::Reject { .. }))
        ));
        assert!(matches!(
            bob.transfers.recv().await.unwrap().event,
            TransferEventKind::Cancelled
        ));
        assert!(!bob.dir.path().join("received").exists());

        let disconnected = alice.offer(&bob).await;
        let id = bob.transfers.recv().await.unwrap().transfer_id;
        drop(disconnected);
        assert!(matches!(
            bob.transfers.recv().await.unwrap().event,
            TransferEventKind::Failed(_)
        ));
        assert!(!bob.engine.resolve_incoming(id, true));
        assert!(!bob.dir.path().join("received").exists());

        let mut active = alice.offer(&bob).await;
        let id = bob.transfers.recv().await.unwrap().transfer_id;
        assert!(bob.engine.resolve_incoming(id, true));
        assert!(matches!(
            bob.transfers.recv().await.unwrap().event,
            TransferEventKind::Queued { .. }
        ));
        assert!(matches!(
            active.next().await,
            Some(Ok(WireMessage::ManifestAck(_)))
        ));
        assert!(bob.engine.cancel(id));
        assert!(matches!(
            bob.transfers.recv().await.unwrap().event,
            TransferEventKind::Cancelled
        ));
        assert!(!bob.engine.cancel(id));
        assert!(!bob.dir.path().join("received/sample.txt").exists());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn silent_peer_times_out_instead_of_stalling() {
    let (server, _client) = duplex(1024);
    let mut framed = Framed::new(server, FrameCodec);
    let error = read_with_timeout(&mut framed, "ChunkAck", Duration::from_millis(10))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("ChunkAck"));
    assert!(error.to_string().contains("超时"));

    let (tx, rx) = oneshot::channel();
    assert_eq!(
        wait_for_consent(&mut framed, rx, Duration::from_millis(10)).await,
        None
    );
    assert!(tx.send(true).is_err(), "late consent must have no effect");
}
