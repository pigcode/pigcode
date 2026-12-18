//! Minimal OS, filesystem, HTTP/1.1, SemVer, and local model context-window helpers shared by
//! coding agent adapters and re-exported by `pigcode-host`.

pub mod fs;
pub mod http;
pub mod model_limits;
pub mod semver;

use std::sync::Once;

use tracing::debug;

static RUSTLS_RING_INIT: Once = Once::new();

/// Explicitly installs `rustls`'s `ring` `CryptoProvider` as the process default (idempotent).
pub fn ensure_rustls_ring_provider() {
    RUSTLS_RING_INIT.call_once(|| {
        if rustls::crypto::ring::default_provider()
            .install_default()
            .is_err()
        {
            debug!("rustls default CryptoProvider was already installed");
        }
    });
}
