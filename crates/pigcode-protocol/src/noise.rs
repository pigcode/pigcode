//! Noise_IK_25519_ChaChaPoly_SHA256 transport built on `snow 0.10` with 6-digit verification codes.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use snow::params::{CipherChoice, DHChoice, HashChoice, NoiseParams};
use snow::resolvers::{CryptoResolver, DefaultResolver};
use snow::types::{Cipher, Dh, Hash, Random};
use snow::{Builder, HandshakeState, TransportState};
use subtle::ConstantTimeEq;
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::domain::{DeviceId, HostId};
use crate::{MAX_NOISE_CIPHERTEXT_BYTES, MAX_NOISE_PLAINTEXT_BYTES, NOISE_AEAD_TAG_BYTES};

/// Noise protocol specification name used across Rust and Dart implementations.
pub const NOISE_PROTOCOL_NAME: &str = "Noise_IK_25519_ChaChaPoly_SHA256";

/// Default Noise handshake prologue for Pigcode v1.
pub const NOISE_DEFAULT_PROLOGUE: &[u8] = b"pigcode-v1";

/// Domain separator for deriving the 6-digit pairing verification code from `handshake_hash`.
pub const PAIRING_CHECK_DOMAIN: &[u8] = b"pigcode-pairing-check-v1";

/// Length of an X25519 static key in raw bytes.
pub const STATIC_KEY_BYTES: usize = 32;

/// Expected length of an unpadded base64url-encoded 32-byte key.
pub const STATIC_KEY_B64URL_LEN: usize = 43;

/// Expected length of a SHA-256 lowercase hexadecimal fingerprint (`hostId` / `deviceId`).
pub const FINGERPRINT_HEX_LEN: usize = 64;

/// Errors produced by Noise key parsing, handshakes, or transport encryption/decryption.
#[derive(Debug, Error)]
pub enum NoiseError {
    #[error("invalid base64url key encoding: expected 43 unpadded chars decoding to 32 bytes")]
    InvalidKeyEncoding,
    #[error("weak or all-zero X25519 key or shared secret rejected")]
    WeakKey,
    #[error("noise plaintext too large: {len} bytes exceeds limit of {max} bytes")]
    PlaintextTooLarge { len: usize, max: usize },
    #[error("noise ciphertext length {len} outside valid range {min}..={max}")]
    InvalidCiphertextLength { len: usize, min: usize, max: usize },
    #[error("noise handshake is not finished yet")]
    HandshakeNotFinished,
    #[error("missing remote static public key after handshake")]
    MissingRemoteStatic,
    #[error("unexpected handshake hash length: expected 32 bytes, got {0}")]
    InvalidHandshakeHashLength(usize),
    #[error("noise crypto error: {0}")]
    Snow(#[from] snow::Error),
}

/// 32-byte X25519 static private key automatically zeroized on drop.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct StaticPrivateKey([u8; STATIC_KEY_BYTES]);

impl fmt::Debug for StaticPrivateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StaticPrivateKey([REDACTED])")
    }
}

impl StaticPrivateKey {
    /// Wraps raw 32-byte private key material.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; STATIC_KEY_BYTES]) -> Self {
        Self(bytes)
    }

    /// Decodes a 43-character unpadded base64url private key seed.
    pub fn from_base64url(encoded: &str) -> Result<Self, NoiseError> {
        let bytes = decode_base64url_32(encoded)?;
        Ok(Self(bytes))
    }

    /// Borrows the raw 32-byte private key.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; STATIC_KEY_BYTES] {
        &self.0
    }

    /// Encodes the private key as 43-character unpadded base64url inside a zeroizing string.
    #[must_use]
    pub fn to_base64url(&self) -> Zeroizing<String> {
        Zeroizing::new(encode_base64url_32(&self.0))
    }
}

/// 32-byte X25519 static public key.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct StaticPublicKey([u8; STATIC_KEY_BYTES]);

impl fmt::Debug for StaticPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "StaticPublicKey({})", self.to_base64url())
    }
}

impl fmt::Display for StaticPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_base64url())
    }
}

impl StaticPublicKey {
    /// Wraps raw 32-byte public key bytes, rejecting an all-zero weak key.
    pub fn from_bytes(bytes: [u8; STATIC_KEY_BYTES]) -> Result<Self, NoiseError> {
        if bool::from(bytes.ct_eq(&[0u8; STATIC_KEY_BYTES])) {
            return Err(NoiseError::WeakKey);
        }
        Ok(Self(bytes))
    }

    /// Decodes a 43-character unpadded base64url public key.
    pub fn from_base64url(encoded: &str) -> Result<Self, NoiseError> {
        let bytes = decode_base64url_32(encoded)?;
        Self::from_bytes(bytes)
    }

    /// Borrows the raw 32-byte public key.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; STATIC_KEY_BYTES] {
        &self.0
    }

    /// Encodes the public key as 43-character unpadded base64url.
    #[must_use]
    pub fn to_base64url(&self) -> String {
        encode_base64url_32(&self.0)
    }

    /// Computes the canonical 64-char lowercase hex fingerprint `sha256_hex(raw_32B_pubkey)`.
    #[must_use]
    pub fn fingerprint_hex(&self) -> String {
        sha256_hex(&self.0)
    }

    /// Derives the canonical [`HostId`] from this static public key.
    #[must_use]
    pub fn to_host_id(&self) -> HostId {
        HostId(self.fingerprint_hex())
    }

    /// Derives the canonical [`DeviceId`] from this static public key.
    #[must_use]
    pub fn to_device_id(&self) -> DeviceId {
        DeviceId(self.fingerprint_hex())
    }
}

/// X25519 static keypair whose private component is zeroized on drop.
#[derive(Debug)]
pub struct StaticKeypair {
    pub private: StaticPrivateKey,
    pub public: StaticPublicKey,
}

impl StaticKeypair {
    /// Generates a fresh X25519 static keypair via `snow`'s OS CSPRNG resolver.
    pub fn generate() -> Result<Self, NoiseError> {
        let builder = Builder::with_resolver(noise_params(), Box::new(StrictCryptoResolver));
        let mut raw = builder.generate_keypair()?;
        let priv_bytes: [u8; STATIC_KEY_BYTES] = raw
            .private
            .as_slice()
            .try_into()
            .map_err(|_| NoiseError::InvalidKeyEncoding)?;
        let pub_bytes: [u8; STATIC_KEY_BYTES] = raw
            .public
            .as_slice()
            .try_into()
            .map_err(|_| NoiseError::InvalidKeyEncoding)?;
        raw.private.zeroize();
        Ok(Self {
            private: StaticPrivateKey::from_bytes(priv_bytes),
            public: StaticPublicKey::from_bytes(pub_bytes)?,
        })
    }

    /// Reconstructs the matching public key for an existing [`StaticPrivateKey`].
    pub fn from_private_key(private: StaticPrivateKey) -> Result<Self, NoiseError> {
        let mut dh = DefaultResolver
            .resolve_dh(&DHChoice::Curve25519)
            .ok_or(snow::Error::Init(snow::error::InitStage::GetDhImpl))?;
        dh.set(private.as_bytes());
        let pub_bytes: [u8; STATIC_KEY_BYTES] = dh
            .pubkey()
            .try_into()
            .map_err(|_| NoiseError::InvalidKeyEncoding)?;
        let public = StaticPublicKey::from_bytes(pub_bytes)?;
        Ok(Self { private, public })
    }
}

/// Noise handshake state wrapper guaranteeing `handshake_hash` and `remote_static` extraction
/// before transitioning into transport mode.
pub struct NoiseHandshake {
    inner: HandshakeState,
}

impl fmt::Debug for NoiseHandshake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoiseHandshake")
            .field("is_initiator", &self.inner.is_initiator())
            .field("is_finished", &self.inner.is_handshake_finished())
            .finish()
    }
}

impl NoiseHandshake {
    /// Starts an IK initiator handshake using the default `"pigcode-v1"` prologue.
    pub fn new_initiator(
        local_private: &StaticPrivateKey,
        remote_public: &StaticPublicKey,
    ) -> Result<Self, NoiseError> {
        Self::new_initiator_with_prologue(local_private, remote_public, NOISE_DEFAULT_PROLOGUE)
    }

    /// Starts an IK initiator handshake with an explicit prologue.
    pub fn new_initiator_with_prologue(
        local_private: &StaticPrivateKey,
        remote_public: &StaticPublicKey,
        prologue: &[u8],
    ) -> Result<Self, NoiseError> {
        Self::new_initiator_with_resolver(
            local_private,
            remote_public,
            prologue,
            Box::new(StrictCryptoResolver),
        )
    }

    /// Starts an IK responder handshake using the default `"pigcode-v1"` prologue.
    pub fn new_responder(local_private: &StaticPrivateKey) -> Result<Self, NoiseError> {
        Self::new_responder_with_prologue(local_private, NOISE_DEFAULT_PROLOGUE)
    }

    /// Starts an IK responder handshake with an explicit prologue.
    pub fn new_responder_with_prologue(
        local_private: &StaticPrivateKey,
        prologue: &[u8],
    ) -> Result<Self, NoiseError> {
        Self::new_responder_with_resolver(local_private, prologue, Box::new(StrictCryptoResolver))
    }

    fn new_initiator_with_resolver(
        local_private: &StaticPrivateKey,
        remote_public: &StaticPublicKey,
        prologue: &[u8],
        resolver: Box<dyn CryptoResolver + Send>,
    ) -> Result<Self, NoiseError> {
        let inner = Builder::with_resolver(noise_params(), resolver)
            .local_private_key(local_private.as_bytes())?
            .remote_public_key(remote_public.as_bytes())?
            .prologue(prologue)?
            .build_initiator()?;
        Ok(Self { inner })
    }

    fn new_responder_with_resolver(
        local_private: &StaticPrivateKey,
        prologue: &[u8],
        resolver: Box<dyn CryptoResolver + Send>,
    ) -> Result<Self, NoiseError> {
        let inner = Builder::with_resolver(noise_params(), resolver)
            .local_private_key(local_private.as_bytes())?
            .prologue(prologue)?
            .build_responder()?;
        Ok(Self { inner })
    }

    /// Writes the next Noise IK handshake message carrying `payload`.
    pub fn write_message(&mut self, payload: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if payload.len() > MAX_NOISE_PLAINTEXT_BYTES {
            return Err(NoiseError::PlaintextTooLarge {
                len: payload.len(),
                max: MAX_NOISE_PLAINTEXT_BYTES,
            });
        }
        let mut out = vec![0u8; MAX_NOISE_CIPHERTEXT_BYTES];
        let written = self.inner.write_message(payload, &mut out)?;
        out.truncate(written);
        Ok(out)
    }

    /// Reads and authenticates an incoming Noise IK handshake message, returning its plaintext payload.
    pub fn read_message(&mut self, message: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if message.is_empty() || message.len() > MAX_NOISE_CIPHERTEXT_BYTES {
            return Err(NoiseError::InvalidCiphertextLength {
                len: message.len(),
                min: 1,
                max: MAX_NOISE_CIPHERTEXT_BYTES,
            });
        }
        let mut out = vec![0u8; message.len()];
        let read = self.inner.read_message(message, &mut out)?;
        out.truncate(read);
        Ok(out)
    }

    /// Returns `true` once both IK handshake messages have completed.
    #[must_use]
    pub fn is_handshake_finished(&self) -> bool {
        self.inner.is_handshake_finished()
    }

    /// Returns the authenticated remote static public key once known.
    pub fn remote_static(&self) -> Result<Option<StaticPublicKey>, NoiseError> {
        match self.inner.get_remote_static() {
            Some(slice) => {
                let bytes: [u8; STATIC_KEY_BYTES] = slice
                    .try_into()
                    .map_err(|_| NoiseError::InvalidKeyEncoding)?;
                Ok(Some(StaticPublicKey::from_bytes(bytes)?))
            }
            None => Ok(None),
        }
    }

    /// Returns the current 32-byte Noise handshake hash `h`.
    pub fn handshake_hash(&self) -> Result<[u8; 32], NoiseError> {
        let slice = self.inner.get_handshake_hash();
        slice
            .try_into()
            .map_err(|_| NoiseError::InvalidHandshakeHashLength(slice.len()))
    }

    /// Extracts `handshake_hash`, `remote_static`, and the 6-digit verification code BEFORE
    /// transitioning the underlying `snow` state into transport mode.
    pub fn into_transport(self) -> Result<NoiseTransport, NoiseError> {
        if !self.inner.is_handshake_finished() {
            return Err(NoiseError::HandshakeNotFinished);
        }
        let handshake_hash = self.handshake_hash()?;
        let remote_static = self
            .remote_static()?
            .ok_or(NoiseError::MissingRemoteStatic)?;
        let verification_code = derive_verification_code(&handshake_hash);
        let transport = self.inner.into_transport_mode()?;
        Ok(NoiseTransport {
            inner: transport,
            handshake_hash,
            remote_static,
            verification_code,
        })
    }
}

/// Authenticated Noise transport session carrying preserved post-handshake metadata.
pub struct NoiseTransport {
    inner: TransportState,
    handshake_hash: [u8; 32],
    remote_static: StaticPublicKey,
    verification_code: String,
}

impl fmt::Debug for NoiseTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoiseTransport")
            .field("remote_static", &self.remote_static)
            .field("verification_code", &self.verification_code)
            .finish()
    }
}

impl NoiseTransport {
    /// Encrypts a single plaintext frame (`<= 65_519 B`) into ciphertext (`<= 65_535 B`).
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if plaintext.len() > MAX_NOISE_PLAINTEXT_BYTES {
            return Err(NoiseError::PlaintextTooLarge {
                len: plaintext.len(),
                max: MAX_NOISE_PLAINTEXT_BYTES,
            });
        }
        let mut out = vec![0u8; plaintext.len() + NOISE_AEAD_TAG_BYTES];
        let written = self.inner.write_message(plaintext, &mut out)?;
        out.truncate(written);
        Ok(out)
    }

    /// Decrypts and authenticates a single ciphertext frame (`16..=65_535 B`).
    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if ciphertext.len() < NOISE_AEAD_TAG_BYTES || ciphertext.len() > MAX_NOISE_CIPHERTEXT_BYTES
        {
            return Err(NoiseError::InvalidCiphertextLength {
                len: ciphertext.len(),
                min: NOISE_AEAD_TAG_BYTES,
                max: MAX_NOISE_CIPHERTEXT_BYTES,
            });
        }
        let mut out = vec![0u8; ciphertext.len() - NOISE_AEAD_TAG_BYTES];
        let read = self.inner.read_message(ciphertext, &mut out)?;
        out.truncate(read);
        Ok(out)
    }

    /// Returns the 32-byte Noise handshake hash captured before entering transport mode.
    #[must_use]
    pub const fn handshake_hash(&self) -> &[u8; 32] {
        &self.handshake_hash
    }

    /// Returns the authenticated remote static public key.
    #[must_use]
    pub const fn remote_static(&self) -> StaticPublicKey {
        self.remote_static
    }

    /// Returns the 6-digit pairing verification code derived from `handshake_hash`.
    #[must_use]
    pub fn verification_code(&self) -> &str {
        &self.verification_code
    }
}

/// Derives the 6-digit zero-padded pairing verification code from a 32-byte Noise handshake hash:
/// `u32::from_be_bytes(SHA-256("pigcode-pairing-check-v1" || handshake_hash)[0..4]) % 1_000_000`.
#[must_use]
pub fn derive_verification_code(handshake_hash: &[u8; 32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(PAIRING_CHECK_DOMAIN);
    hasher.update(handshake_hash);
    let digest = hasher.finalize();
    let value = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{value:06}")
}

/// Computes lowercase hexadecimal SHA-256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(digest)
}

/// Returns `true` if `value` is a canonical 64-character lowercase hexadecimal identifier.
#[must_use]
pub fn is_valid_hex_id(value: &str) -> bool {
    value.len() == FINGERPRINT_HEX_LEN
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Compares two byte secrets in constant time by hashing both with SHA-256 first.
#[must_use]
pub fn constant_time_eq_sha256(a: &[u8], b: &[u8]) -> bool {
    let ha = Sha256::digest(a);
    let hb = Sha256::digest(b);
    bool::from(ha.as_slice().ct_eq(hb.as_slice()))
}

/// Encodes 32 raw bytes as 43-character unpadded base64url.
#[must_use]
pub fn encode_base64url_32(bytes: &[u8; 32]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Strictly decodes a 43-character unpadded base64url string into 32 bytes.
pub fn decode_base64url_32(encoded: &str) -> Result<[u8; 32], NoiseError> {
    if encoded.len() != STATIC_KEY_B64URL_LEN {
        return Err(NoiseError::InvalidKeyEncoding);
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| NoiseError::InvalidKeyEncoding)?;
    decoded
        .try_into()
        .map_err(|_| NoiseError::InvalidKeyEncoding)
}

fn noise_params() -> NoiseParams {
    NOISE_PROTOCOL_NAME
        .parse()
        .expect("static Noise_IK_25519_ChaChaPoly_SHA256 params must parse")
}

/// Wraps `DefaultResolver`'s Curve25519 DH to reject all-zero shared secrets from low-order points.
struct StrictDh25519 {
    inner: Box<dyn Dh>,
}

impl Dh for StrictDh25519 {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn pub_len(&self) -> usize {
        self.inner.pub_len()
    }

    fn priv_len(&self) -> usize {
        self.inner.priv_len()
    }

    fn set(&mut self, privkey: &[u8]) {
        self.inner.set(privkey);
    }

    fn generate(&mut self, rng: &mut dyn Random) -> Result<(), snow::Error> {
        self.inner.generate(rng)
    }

    fn pubkey(&self) -> &[u8] {
        self.inner.pubkey()
    }

    fn privkey(&self) -> &[u8] {
        self.inner.privkey()
    }

    fn dh(&self, pubkey: &[u8], out: &mut [u8]) -> Result<(), snow::Error> {
        self.inner.dh(pubkey, out)?;
        let len = self.dh_len().min(out.len());
        if len == STATIC_KEY_BYTES && bool::from(out[..STATIC_KEY_BYTES].ct_eq(&[0u8; 32])) {
            return Err(snow::Error::Dh);
        }
        Ok(())
    }
}

/// Production crypto resolver delegating to `snow::resolvers::DefaultResolver` while enforcing
/// constant-time rejection of all-zero X25519 DH outputs.
struct StrictCryptoResolver;

impl CryptoResolver for StrictCryptoResolver {
    fn resolve_rng(&self) -> Option<Box<dyn Random>> {
        DefaultResolver.resolve_rng()
    }

    fn resolve_dh(&self, choice: &DHChoice) -> Option<Box<dyn Dh>> {
        let inner = DefaultResolver.resolve_dh(choice)?;
        if matches!(choice, DHChoice::Curve25519) {
            Some(Box::new(StrictDh25519 { inner }))
        } else {
            Some(inner)
        }
    }

    fn resolve_hash(&self, choice: &HashChoice) -> Option<Box<dyn Hash>> {
        DefaultResolver.resolve_hash(choice)
    }

    fn resolve_cipher(&self, choice: &CipherChoice) -> Option<Box<dyn Cipher>> {
        DefaultResolver.resolve_cipher(choice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    struct FixedRng {
        bytes: [u8; 32],
        used: bool,
    }

    impl Random for FixedRng {
        fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), snow::Error> {
            if self.used || dest.len() != self.bytes.len() {
                return Err(snow::Error::Rng);
            }
            dest.copy_from_slice(&self.bytes);
            self.used = true;
            Ok(())
        }
    }

    struct FixedRngResolver {
        ephemeral: [u8; 32],
    }

    impl FixedRngResolver {
        fn new(ephemeral: [u8; 32]) -> Self {
            Self { ephemeral }
        }
    }

    impl CryptoResolver for FixedRngResolver {
        fn resolve_rng(&self) -> Option<Box<dyn Random>> {
            Some(Box::new(FixedRng {
                bytes: self.ephemeral,
                used: false,
            }))
        }

        fn resolve_dh(&self, choice: &DHChoice) -> Option<Box<dyn Dh>> {
            StrictCryptoResolver.resolve_dh(choice)
        }

        fn resolve_hash(&self, choice: &HashChoice) -> Option<Box<dyn Hash>> {
            StrictCryptoResolver.resolve_hash(choice)
        }

        fn resolve_cipher(&self, choice: &CipherChoice) -> Option<Box<dyn Cipher>> {
            StrictCryptoResolver.resolve_cipher(choice)
        }
    }

    #[derive(Debug, Deserialize)]
    struct NoiseFixtureFile {
        vectors: Vec<NoiseFixtureVector>,
    }

    #[derive(Debug, Deserialize)]
    struct NoiseFixtureVector {
        name: String,
        protocol_name: String,
        init_prologue: String,
        resp_prologue: String,
        init_static: String,
        init_ephemeral: String,
        init_remote_static: String,
        resp_static: String,
        resp_ephemeral: String,
        handshake_hash: String,
        verification_code: String,
        messages: Vec<NoiseFixtureMessage>,
    }

    #[derive(Debug, Deserialize)]
    struct NoiseFixtureMessage {
        payload: String,
        ciphertext: String,
    }

    fn decode_hex_32(s: &str) -> [u8; 32] {
        hex::decode(s)
            .expect("valid hex")
            .try_into()
            .expect("32 bytes")
    }

    #[test]
    fn keypair_generation_encoding_and_fingerprint_roundtrip() {
        let kp = StaticKeypair::generate().expect("generate keypair");
        let b64 = kp.public.to_base64url();
        assert_eq!(b64.len(), STATIC_KEY_B64URL_LEN);

        let parsed = StaticPublicKey::from_base64url(&b64).expect("parse pubkey");
        assert_eq!(parsed, kp.public);

        let fp = kp.public.fingerprint_hex();
        assert!(is_valid_hex_id(&fp));

        let rebuilt = StaticKeypair::from_private_key(kp.private.clone()).expect("derive pubkey");
        assert_eq!(rebuilt.public, kp.public);

        let priv_b64 = kp.private.to_base64url();
        let parsed_priv = StaticPrivateKey::from_base64url(&priv_b64).expect("parse privkey");
        assert_eq!(parsed_priv.as_bytes(), kp.private.as_bytes());
        assert_eq!(format!("{:?}", kp.private), "StaticPrivateKey([REDACTED])");
    }

    #[test]
    fn rejects_weak_or_malformed_keys() {
        assert!(matches!(
            StaticPublicKey::from_bytes([0u8; 32]),
            Err(NoiseError::WeakKey)
        ));
        assert!(matches!(
            StaticPublicKey::from_base64url("too-short"),
            Err(NoiseError::InvalidKeyEncoding)
        ));
        // Standard base64 with '=' padding must fail strict 43-char check.
        let padded = format!("{}=", encode_base64url_32(&[7u8; 32]));
        assert!(matches!(
            StaticPublicKey::from_base64url(&padded),
            Err(NoiseError::InvalidKeyEncoding)
        ));
    }

    #[test]
    fn handshake_transport_tamper_and_boundary_checks() {
        let host = StaticKeypair::generate().expect("host kp");
        let peer = StaticKeypair::generate().expect("peer kp");

        let mut init =
            NoiseHandshake::new_initiator(&peer.private, &host.public).expect("initiator");
        let mut resp = NoiseHandshake::new_responder(&host.private).expect("responder");

        let msg0_payload = br#"{"type":"device.connect"}"#;
        let msg0 = init.write_message(msg0_payload).expect("write msg0");
        let resp_msg0 = resp.read_message(&msg0).expect("read msg0");
        assert_eq!(resp_msg0, msg0_payload);
        assert_eq!(resp.remote_static().expect("rs"), Some(peer.public));

        // Transition before msg1 must fail.
        let unfinished_resp = NoiseHandshake::new_responder(&host.private).expect("resp2");
        assert!(matches!(
            unfinished_resp.into_transport(),
            Err(NoiseError::HandshakeNotFinished)
        ));

        let msg1 = resp.write_message(&[]).expect("write msg1");
        let init_msg1 = init.read_message(&msg1).expect("read msg1");
        assert!(init_msg1.is_empty());

        let mut init_t = init.into_transport().expect("init transport");
        let mut resp_t = resp.into_transport().expect("resp transport");

        assert_eq!(init_t.handshake_hash(), resp_t.handshake_hash());
        assert_eq!(init_t.verification_code(), resp_t.verification_code());
        assert_eq!(init_t.verification_code().len(), 6);
        assert!(
            init_t
                .verification_code()
                .bytes()
                .all(|b| b.is_ascii_digit())
        );
        assert_eq!(init_t.remote_static(), host.public);
        assert_eq!(resp_t.remote_static(), peer.public);

        // Exact max plaintext boundary (65_519 B -> 65_535 B ciphertext).
        let max_pt = vec![b'a'; MAX_NOISE_PLAINTEXT_BYTES];
        let max_ct = init_t.encrypt(&max_pt).expect("encrypt max plaintext");
        assert_eq!(max_ct.len(), MAX_NOISE_CIPHERTEXT_BYTES);
        let max_dec = resp_t.decrypt(&max_ct).expect("decrypt max ciphertext");
        assert_eq!(max_dec, max_pt);

        // Over-limit plaintext (65_520 B) must be rejected before encryption.
        let over_pt = vec![b'b'; MAX_NOISE_PLAINTEXT_BYTES + 1];
        assert!(matches!(
            init_t.encrypt(&over_pt),
            Err(NoiseError::PlaintextTooLarge { .. })
        ));

        // Tampered ciphertext must be rejected.
        let mut ct = resp_t.encrypt(b"hello pigcode").expect("encrypt");
        let last = ct.len() - 1;
        ct[last] ^= 0x01;
        assert!(init_t.decrypt(&ct).is_err());

        // Oversized or undersized ciphertext must be rejected cleanly.
        assert!(matches!(
            init_t.decrypt(&[0u8; 15]),
            Err(NoiseError::InvalidCiphertextLength { .. })
        ));
        assert!(matches!(
            init_t.decrypt(&vec![0u8; MAX_NOISE_CIPHERTEXT_BYTES + 1]),
            Err(NoiseError::InvalidCiphertextLength { .. })
        ));
    }

    #[test]
    fn rejects_low_order_curve25519_public_key_during_dh() {
        // Low-order Curve25519 point (u = 1) yields an all-zero X25519 shared secret.
        let mut low_order = [0u8; 32];
        low_order[0] = 1;
        let weak_remote = StaticPublicKey::from_bytes(low_order).expect("non-zero bytes");
        let peer = StaticKeypair::generate().expect("peer kp");

        let mut init =
            NoiseHandshake::new_initiator(&peer.private, &weak_remote).expect("initiator");
        let err = init
            .write_message(b"test")
            .expect_err("low-order point must fail DH");
        assert!(matches!(err, NoiseError::Snow(snow::Error::Dh)));
    }

    #[test]
    fn handshake_rejects_oversized_payload_without_panicking() {
        let host = StaticKeypair::generate().expect("host kp");
        let peer = StaticKeypair::generate().expect("peer kp");
        let mut init = NoiseHandshake::new_initiator(&peer.private, &host.public).expect("init");
        // IK msg 0 adds 96B overhead, so 65_500B exceeds 65_535B total Noise frame limit.
        let too_large_for_handshake = vec![b'p'; 65_500];
        assert!(init.write_message(&too_large_for_handshake).is_err());
    }

    #[test]
    fn golden_noise_ik_vectors_match_byte_for_byte() {
        let raw = include_str!("../fixtures/noise-ik-v1.json");
        let file: NoiseFixtureFile = serde_json::from_str(raw).expect("parse noise-ik-v1.json");
        assert!(
            file.vectors.len() >= 3,
            "expected cacophony, empty-prologue, and pigcode-v1 vectors"
        );

        for vector in &file.vectors {
            assert_eq!(vector.protocol_name, NOISE_PROTOCOL_NAME);
            assert!(
                vector.messages.len() >= 4,
                "vector {} must cover msg_0..msg_3",
                vector.name
            );

            let init_static = StaticPrivateKey::from_bytes(decode_hex_32(&vector.init_static));
            let resp_static = StaticPrivateKey::from_bytes(decode_hex_32(&vector.resp_static));
            let init_remote_static =
                StaticPublicKey::from_bytes(decode_hex_32(&vector.init_remote_static))
                    .expect("valid remote static");
            let resp_derived =
                StaticKeypair::from_private_key(resp_static.clone()).expect("derive resp pub");
            assert_eq!(
                resp_derived.public, init_remote_static,
                "vector {} resp public key mismatch",
                vector.name
            );

            let init_ephemeral = decode_hex_32(&vector.init_ephemeral);
            let resp_ephemeral = decode_hex_32(&vector.resp_ephemeral);
            let init_prologue = hex::decode(&vector.init_prologue).expect("init_prologue hex");
            let resp_prologue = hex::decode(&vector.resp_prologue).expect("resp_prologue hex");

            let mut init = NoiseHandshake::new_initiator_with_resolver(
                &init_static,
                &init_remote_static,
                &init_prologue,
                Box::new(FixedRngResolver::new(init_ephemeral)),
            )
            .expect("build initiator");
            let mut resp = NoiseHandshake::new_responder_with_resolver(
                &resp_static,
                &resp_prologue,
                Box::new(FixedRngResolver::new(resp_ephemeral)),
            )
            .expect("build responder");

            // msg 0: initiator -> responder
            let p0 = hex::decode(&vector.messages[0].payload).expect("p0");
            let c0_expected = hex::decode(&vector.messages[0].ciphertext).expect("c0");
            let c0 = init.write_message(&p0).expect("write msg0");
            assert_eq!(c0, c0_expected, "vector {} msg_0 ciphertext", vector.name);
            let p0_read = resp.read_message(&c0).expect("read msg0");
            assert_eq!(p0_read, p0, "vector {} msg_0 payload", vector.name);

            // msg 1: responder -> initiator
            let p1 = hex::decode(&vector.messages[1].payload).expect("p1");
            let c1_expected = hex::decode(&vector.messages[1].ciphertext).expect("c1");
            let c1 = resp.write_message(&p1).expect("write msg1");
            assert_eq!(c1, c1_expected, "vector {} msg_1 ciphertext", vector.name);
            let p1_read = init.read_message(&c1).expect("read msg1");
            assert_eq!(p1_read, p1, "vector {} msg_1 payload", vector.name);

            let mut init_t = init.into_transport().expect("init transport");
            let mut resp_t = resp.into_transport().expect("resp transport");

            let expected_hash = decode_hex_32(&vector.handshake_hash);
            assert_eq!(
                init_t.handshake_hash(),
                &expected_hash,
                "vector {} init handshake_hash",
                vector.name
            );
            assert_eq!(
                resp_t.handshake_hash(),
                &expected_hash,
                "vector {} resp handshake_hash",
                vector.name
            );
            assert_eq!(
                init_t.verification_code(),
                vector.verification_code,
                "vector {} init verification_code",
                vector.name
            );
            assert_eq!(
                resp_t.verification_code(),
                vector.verification_code,
                "vector {} resp verification_code",
                vector.name
            );

            // Transport messages alternate: msg 2 (init -> resp), msg 3 (resp -> init), ...
            for (idx, msg) in vector.messages.iter().enumerate().skip(2) {
                let pt = hex::decode(&msg.payload).expect("payload hex");
                let ct_expected = hex::decode(&msg.ciphertext).expect("ct hex");
                let (ct, pt_read) = if idx % 2 == 0 {
                    let ct = init_t.encrypt(&pt).expect("init encrypt");
                    let dec = resp_t.decrypt(&ct).expect("resp decrypt");
                    (ct, dec)
                } else {
                    let ct = resp_t.encrypt(&pt).expect("resp encrypt");
                    let dec = init_t.decrypt(&ct).expect("init decrypt");
                    (ct, dec)
                };
                assert_eq!(
                    ct, ct_expected,
                    "vector {} msg_{idx} ciphertext",
                    vector.name
                );
                assert_eq!(pt_read, pt, "vector {} msg_{idx} payload", vector.name);
            }
        }
    }
}
