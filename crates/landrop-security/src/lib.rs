pub mod identity;
pub mod trust_store;
pub mod pairing;
pub mod verifier;

pub use identity::{DeviceIdentity, CertFingerprint};
pub use trust_store::TrustStore;
pub use pairing::PairingManager;

/// Version 2 requires mutual device authentication and explicit receive approval.
pub const ALPN_PROTOCOL: &[u8] = b"landrop/2";
