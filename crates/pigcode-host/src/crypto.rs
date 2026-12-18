//! Local `local:v1:` AES-256-GCM credential sealing, master key management,
//! and `agents/.secrets/<uuid>` sealed secret slot storage.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use aes_gcm::aead::AeadInPlace;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce, Tag};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tracing::warn;
use zeroize::{Zeroize, Zeroizing};

use crate::config::{
    ConfigError, ExclusiveCreateOutcome, HOST_CREDENTIAL_KEY_FILE_NAME,
    create_private_file_exclusive, ensure_private_dir, ensure_profile_dir,
    tighten_private_file_permissions, write_private_file_atomic,
};

/// Environment variable overriding `<profileDir>/credential.key`.
pub const ENV_CREDENTIAL_KEY: &str = "PIGCODE_CREDENTIAL_KEY";

/// Canonical filename for the persisted master key inside `profileDir`.
pub const CREDENTIAL_KEY_FILE_NAME: &str = HOST_CREDENTIAL_KEY_FILE_NAME;

/// Exact wire prefix required for all sealed local credentials.
pub const SEALED_PREFIX: &str = "local:v1:";

/// Fixed AES-256-GCM Additional Authenticated Data (AAD) for `local:v1:` credentials.
pub const CREDENTIAL_AAD: &[u8] = b"pigcode.credential.v1";

/// AES-256 master key length in bytes.
pub const MASTER_KEY_BYTES: usize = 32;

/// AES-256-GCM nonce length in bytes.
pub const NONCE_BYTES: usize = 12;

/// AES-256-GCM authentication tag length in bytes.
pub const TAG_BYTES: usize = 16;

/// Where a [`MasterKey`] was loaded from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MasterKeySource {
    /// Loaded from `PIGCODE_CREDENTIAL_KEY`.
    Env,
    /// Loaded from or atomically created at `<profileDir>/credential.key`.
    File(PathBuf),
    /// Supplied directly in memory (e.g. tests or KMS integration).
    Memory,
}

/// Errors produced by master key resolution, `local:v1:` sealing/unsealing, or secret slots.
#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("failed to prepare credential directory: {0}")]
    Config(#[from] ConfigError),
    #[error("invalid master key in `{ENV_CREDENTIAL_KEY}`: {reason}")]
    InvalidEnvMasterKey { reason: String },
    #[error("invalid master key file `{path}`: {reason}")]
    InvalidKeyFile { path: PathBuf, reason: String },
    #[error("invalid master key encoding: {reason}")]
    InvalidMasterKey { reason: String },
    #[error("sealed value does not start with `{SEALED_PREFIX}`")]
    UnsupportedFormat,
    #[error("malformed `local:v1:` payload: {reason}")]
    MalformedSealedPayload { reason: String },
    #[error("AES-256-GCM encryption failed")]
    EncryptionFailed,
    #[error("AES-256-GCM authentication or decryption failed")]
    DecryptionFailed,
    #[error("decrypted credential is not valid UTF-8")]
    InvalidUtf8,
    #[error("invalid agent secret slot identifier `{id}`")]
    InvalidSecretSlotId { id: String },
    #[error("failed to serialize or deserialize secret JSON: {0}")]
    SecretJson(#[source] serde_json::Error),
    #[error("filesystem error at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// 32-byte AES-256-GCM master key kept in [`Zeroizing`] memory.
#[derive(Clone)]
pub struct MasterKey {
    key: Zeroizing<[u8; MASTER_KEY_BYTES]>,
    source: MasterKeySource,
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MasterKey")
            .field("key", &"[REDACTED]")
            .field("source", &self.source)
            .finish()
    }
}

impl MasterKey {
    /// Wraps raw 32-byte key material in [`Zeroizing`] memory.
    #[must_use]
    pub fn from_bytes(bytes: [u8; MASTER_KEY_BYTES]) -> Self {
        Self {
            key: Zeroizing::new(bytes),
            source: MasterKeySource::Memory,
        }
    }

    /// Parses a master key string (64-char hex or 43/44-char standard base64 / base64url).
    pub fn parse(raw: &str) -> Result<Self, CryptoError> {
        let key = parse_master_key_bytes(raw)?;
        Ok(Self {
            key,
            source: MasterKeySource::Memory,
        })
    }

    /// Resolves the host master key using RFC 02 §3 precedence:
    /// 1. `PIGCODE_CREDENTIAL_KEY` (when trimmed non-empty; invalid value MUST fail immediately
    ///    and NEVER silently fall back to `credential.key`).
    /// 2. `<profileDir>/credential.key` (read & tighten to `0o600`, or atomically create with
    ///    `O_EXCL` + `0o600` + `sync_all()` + `hard_link`).
    pub fn load_or_create(profile_dir: &Path) -> Result<Self, CryptoError> {
        let env_val = std::env::var(ENV_CREDENTIAL_KEY).ok().map(Zeroizing::new);
        Self::load_or_create_with_env(profile_dir, env_val.as_deref().map(String::as_str))
    }

    /// Same as [`Self::load_or_create`], accepting an explicit environment variable value instead
    /// of reading process environment variables.
    pub fn load_or_create_with_env(
        profile_dir: &Path,
        env_value: Option<&str>,
    ) -> Result<Self, CryptoError> {
        if let Some(raw) = env_value {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let key = parse_master_key_bytes(trimmed).map_err(|err| {
                    CryptoError::InvalidEnvMasterKey {
                        reason: err.to_string(),
                    }
                })?;
                return Ok(Self {
                    key,
                    source: MasterKeySource::Env,
                });
            }
        }

        ensure_profile_dir(profile_dir)?;
        let key_path = profile_dir.join(CREDENTIAL_KEY_FILE_NAME);

        match read_key_file(&key_path) {
            Ok(Some(key)) => {
                return Ok(Self {
                    key,
                    source: MasterKeySource::File(key_path),
                });
            }
            Ok(None) => {}
            Err(err) => return Err(err),
        }

        let mut generated = Zeroizing::new([0u8; MASTER_KEY_BYTES]);
        OsRng.fill_bytes(&mut *generated);
        let encoded = Zeroizing::new(format!("{}\n", hex::encode(*generated)));

        match create_private_file_exclusive(&key_path, encoded.as_bytes()).map_err(|source| {
            CryptoError::Io {
                path: key_path.clone(),
                source,
            }
        })? {
            ExclusiveCreateOutcome::Created => Ok(Self {
                key: generated,
                source: MasterKeySource::File(key_path),
            }),
            ExclusiveCreateOutcome::AlreadyExists => {
                let existing = read_key_file(&key_path)?.ok_or_else(|| CryptoError::Io {
                    path: key_path.clone(),
                    source: io::Error::new(
                        io::ErrorKind::NotFound,
                        "credential.key disappeared after AlreadyExists",
                    ),
                })?;
                Ok(Self {
                    key: existing,
                    source: MasterKeySource::File(key_path),
                })
            }
        }
    }

    /// Borrows the raw 32-byte key material.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; MASTER_KEY_BYTES] {
        &self.key
    }

    /// Returns where this key was loaded from.
    #[must_use]
    pub fn source(&self) -> &MasterKeySource {
        &self.source
    }

    /// Seals arbitrary bytes into `local:v1:<iv_b64url>:<tag_b64url>:<ciphertext_b64url>`
    /// using a fresh OS CSPRNG 12-byte nonce and fixed AAD [`CREDENTIAL_AAD`].
    pub fn seal_bytes(&self, plaintext: &[u8]) -> Result<String, CryptoError> {
        let mut nonce = [0u8; NONCE_BYTES];
        OsRng.fill_bytes(&mut nonce);
        self.seal_bytes_with_nonce_and_aad(plaintext, nonce, CREDENTIAL_AAD)
    }

    /// Seals a UTF-8 string (including empty strings) into `local:v1:...`.
    pub fn seal_str(&self, plaintext: &str) -> Result<String, CryptoError> {
        self.seal_bytes(plaintext.as_bytes())
    }

    /// Deterministic sealing helper with explicit nonce and AAD (for test vectors and AAD tests).
    ///
    /// Never reuse a `(key, nonce)` pair in production; call [`Self::seal_bytes`] or
    /// [`Self::seal_str`] instead.
    pub fn seal_bytes_with_nonce_and_aad(
        &self,
        plaintext: &[u8],
        nonce: [u8; NONCE_BYTES],
        aad: &[u8],
    ) -> Result<String, CryptoError> {
        let cipher = Aes256Gcm::new((&*self.key).into());
        let mut buffer = plaintext.to_vec();
        let tag = cipher
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), aad, &mut buffer)
            .map_err(|_| CryptoError::EncryptionFailed)?;

        let iv_b64 = URL_SAFE_NO_PAD.encode(nonce);
        let tag_b64 = URL_SAFE_NO_PAD.encode(tag.as_slice());
        let ct_b64 = URL_SAFE_NO_PAD.encode(&buffer);

        Ok(format!("{SEALED_PREFIX}{iv_b64}:{tag_b64}:{ct_b64}"))
    }

    /// Unseals a `local:v1:...` string using fixed AAD [`CREDENTIAL_AAD`], returning
    /// zeroizing plaintext bytes.
    pub fn unseal_bytes(&self, sealed: &str) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        self.unseal_bytes_with_aad(sealed, CREDENTIAL_AAD)
    }

    /// Unseals a `local:v1:...` string using fixed AAD [`CREDENTIAL_AAD`], returning a
    /// zeroizing UTF-8 string.
    pub fn unseal_str(&self, sealed: &str) -> Result<Zeroizing<String>, CryptoError> {
        self.unseal_str_with_aad(sealed, CREDENTIAL_AAD)
    }

    /// Unseals a `local:v1:...` string using an explicit AAD (for AAD verification tests).
    pub fn unseal_bytes_with_aad(
        &self,
        sealed: &str,
        aad: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let parsed = parse_sealed_envelope(sealed)?;
        let cipher = Aes256Gcm::new((&*self.key).into());
        let mut buffer = Zeroizing::new(parsed.ciphertext);

        cipher
            .decrypt_in_place_detached(
                Nonce::from_slice(&parsed.nonce),
                aad,
                &mut buffer,
                Tag::from_slice(&parsed.tag),
            )
            .map_err(|_| CryptoError::DecryptionFailed)?;

        Ok(buffer)
    }

    /// Unseals a `local:v1:...` string using an explicit AAD and validates UTF-8.
    pub fn unseal_str_with_aad(
        &self,
        sealed: &str,
        aad: &[u8],
    ) -> Result<Zeroizing<String>, CryptoError> {
        let mut bytes = self.unseal_bytes_with_aad(sealed, aad)?;
        let owned = std::mem::take(&mut *bytes);
        match String::from_utf8(owned) {
            Ok(text) => Ok(Zeroizing::new(text)),
            Err(err) => {
                let mut raw = err.into_bytes();
                raw.zeroize();
                Err(CryptoError::InvalidUtf8)
            }
        }
    }
}

/// Returns `true` if `value` carries the `local:v1:` sealed credential prefix.
#[must_use]
pub fn is_sealed_value(value: &str) -> bool {
    value.starts_with(SEALED_PREFIX)
}

/// Parses a 32-byte master key from 64-char hex or 43/44-char standard base64 / base64url.
pub fn parse_master_key_bytes(raw: &str) -> Result<Zeroizing<[u8; MASTER_KEY_BYTES]>, CryptoError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CryptoError::InvalidMasterKey {
            reason: "key is empty".into(),
        });
    }

    let decoded: Zeroizing<Vec<u8>> = if trimmed.len() == MASTER_KEY_BYTES * 2 {
        let bytes = hex::decode(trimmed).map_err(|err| CryptoError::InvalidMasterKey {
            reason: format!("invalid 64-character hex key: {err}"),
        })?;
        Zeroizing::new(bytes)
    } else if trimmed.len() == 43 || trimmed.len() == 44 {
        decode_base64_master_key(trimmed)?
    } else {
        return Err(CryptoError::InvalidMasterKey {
            reason: format!(
                "expected 64-char hex or 43/44-char base64/base64url, got {} chars",
                trimmed.len()
            ),
        });
    };

    if decoded.len() != MASTER_KEY_BYTES {
        return Err(CryptoError::InvalidMasterKey {
            reason: format!(
                "expected {MASTER_KEY_BYTES} decoded bytes, got {}",
                decoded.len()
            ),
        });
    }

    let mut out = Zeroizing::new([0u8; MASTER_KEY_BYTES]);
    out.copy_from_slice(&decoded);
    Ok(out)
}

/// Sealed storage wrapper for `<profileDir>/agents/.secrets/<uuid>` private Agent credential slots.
#[derive(Debug, Clone)]
pub struct AgentSecretStore {
    secrets_dir: PathBuf,
    master_key: MasterKey,
}

impl AgentSecretStore {
    /// Targets `<profile_dir>/agents/.secrets` using `master_key`.
    #[must_use]
    pub fn in_profile_dir(profile_dir: &Path, master_key: MasterKey) -> Self {
        Self {
            secrets_dir: profile_dir.join("agents").join(".secrets"),
            master_key,
        }
    }

    /// Store encrypted probe results separately from genuine credentials.
    pub(crate) fn model_snapshots(&self, profile: &Path) -> Self {
        Self {
            secrets_dir: profile.join("cache/agent-models"),
            master_key: self.master_key.clone(),
        }
    }

    /// Command payloads can contain user credentials. Do not put an unkeyed
    /// digest of them in command receipts or settings.
    pub(crate) fn command_fingerprint(&self, method: &str, payload: &[u8]) -> String {
        use ring::hmac;
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.master_key.as_bytes());
        let mut context = hmac::Context::with_key(&key);
        context.update(b"pigcode.agent-command.v1");
        context.update(method.as_bytes());
        context.update(&[0]);
        context.update(payload);
        hex::encode(context.sign().as_ref())
    }

    /// Returns `<profileDir>/agents/.secrets`.
    #[must_use]
    pub fn secrets_dir(&self) -> &Path {
        &self.secrets_dir
    }

    /// Validates `secret_id` (preventing path traversal) and returns its file path.
    pub fn secret_path(&self, secret_id: &str) -> Result<PathBuf, CryptoError> {
        validate_secret_slot_id(secret_id)?;
        Ok(self.secrets_dir.join(secret_id))
    }

    /// Seals `plaintext` as `local:v1:...` and atomically writes `<profileDir>/agents/.secrets/<secret_id>`
    /// with `0o600` permissions on POSIX (`0o700` on parent directories).
    pub fn seal_slot(&self, secret_id: &str, plaintext: &[u8]) -> Result<PathBuf, CryptoError> {
        let path = self.secret_path(secret_id)?;
        if let Some(agents_dir) = self.secrets_dir.parent() {
            ensure_private_dir(agents_dir)?;
        }
        ensure_private_dir(&self.secrets_dir)?;

        let sealed = self.master_key.seal_bytes(plaintext)?;
        let content = format!("{sealed}\n");
        write_private_file_atomic(&path, content.as_bytes()).map_err(|source| CryptoError::Io {
            path: path.clone(),
            source,
        })?;
        Ok(path)
    }

    /// Seals a UTF-8 string into `<profileDir>/agents/.secrets/<secret_id>`.
    pub fn seal_slot_str(&self, secret_id: &str, plaintext: &str) -> Result<PathBuf, CryptoError> {
        self.seal_slot(secret_id, plaintext.as_bytes())
    }

    /// Serializes `value` as JSON and seals it into `<profileDir>/agents/.secrets/<secret_id>`.
    pub fn seal_slot_json<T: Serialize>(
        &self,
        secret_id: &str,
        value: &T,
    ) -> Result<PathBuf, CryptoError> {
        let payload = Zeroizing::new(serde_json::to_vec(value).map_err(CryptoError::SecretJson)?);
        self.seal_slot(secret_id, &payload)
    }

    /// Reads and unseals `<profileDir>/agents/.secrets/<secret_id>`.
    ///
    /// Returns `Ok(None)` if the slot does not exist.
    pub fn unseal_slot(&self, secret_id: &str) -> Result<Option<Zeroizing<Vec<u8>>>, CryptoError> {
        let path = self.secret_path(secret_id)?;
        let raw = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(CryptoError::Io { path, source }),
        };

        if let Err(err) = tighten_private_file_permissions(&path) {
            warn!(
                path = %path.display(),
                error = %err,
                "failed to tighten agent secret file permissions to 0o600"
            );
        }

        let trimmed = raw.trim();
        let plaintext = self.master_key.unseal_bytes(trimmed)?;
        Ok(Some(plaintext))
    }

    /// Reads and unseals `<profileDir>/agents/.secrets/<secret_id>` as a zeroizing UTF-8 string.
    pub fn unseal_slot_str(
        &self,
        secret_id: &str,
    ) -> Result<Option<Zeroizing<String>>, CryptoError> {
        let Some(mut bytes) = self.unseal_slot(secret_id)? else {
            return Ok(None);
        };
        let owned = std::mem::take(&mut *bytes);
        match String::from_utf8(owned) {
            Ok(text) => Ok(Some(Zeroizing::new(text))),
            Err(err) => {
                let mut raw = err.into_bytes();
                raw.zeroize();
                Err(CryptoError::InvalidUtf8)
            }
        }
    }

    /// Reads, unseals, and deserializes a JSON secret from `<profileDir>/agents/.secrets/<secret_id>`.
    pub fn unseal_slot_json<T: DeserializeOwned>(
        &self,
        secret_id: &str,
    ) -> Result<Option<T>, CryptoError> {
        let Some(bytes) = self.unseal_slot(secret_id)? else {
            return Ok(None);
        };
        let parsed = serde_json::from_slice(&bytes).map_err(CryptoError::SecretJson)?;
        Ok(Some(parsed))
    }

    /// Deletes `<profileDir>/agents/.secrets/<secret_id>`. Returns `true` if a file was removed.
    pub fn delete_slot(&self, secret_id: &str) -> Result<bool, CryptoError> {
        let path = self.secret_path(secret_id)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(CryptoError::Io { path, source }),
        }
    }
}

impl pigcode_agents::probes::ProbeSnapshotStore for AgentSecretStore {
    fn load_snapshot(&self, instance_id: &str, max_bytes: usize) -> Option<Vec<u8>> {
        let slot = self.command_fingerprint("model-list-id", instance_id.as_bytes());
        let meta = self.secret_path(&slot).ok()?.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > max_bytes as u64 {
            return None;
        }
        self.unseal_slot(&slot).ok()?.map(|bytes| bytes.to_vec())
    }

    fn save_snapshot(&self, instance_id: &str, encoded: &[u8]) -> bool {
        let slot = self.command_fingerprint("model-list-id", instance_id.as_bytes());
        self.seal_slot(&slot, encoded).is_ok()
    }

    fn delete_snapshot(&self, instance_id: &str) -> bool {
        let slot = self.command_fingerprint("model-list-id", instance_id.as_bytes());
        self.delete_slot(&slot).is_ok()
    }
}

struct ParsedEnvelope {
    nonce: [u8; NONCE_BYTES],
    tag: [u8; TAG_BYTES],
    ciphertext: Vec<u8>,
}

fn parse_sealed_envelope(sealed: &str) -> Result<ParsedEnvelope, CryptoError> {
    let Some(rest) = sealed.strip_prefix(SEALED_PREFIX) else {
        return Err(CryptoError::UnsupportedFormat);
    };

    let mut parts = rest.split(':');
    let Some(iv_b64) = parts.next() else {
        return Err(CryptoError::MalformedSealedPayload {
            reason: "missing iv segment".into(),
        });
    };
    let Some(tag_b64) = parts.next() else {
        return Err(CryptoError::MalformedSealedPayload {
            reason: "missing tag segment".into(),
        });
    };
    let Some(ct_b64) = parts.next() else {
        return Err(CryptoError::MalformedSealedPayload {
            reason: "missing ciphertext segment".into(),
        });
    };
    if parts.next().is_some() {
        return Err(CryptoError::MalformedSealedPayload {
            reason: "unexpected extra ':' delimiter".into(),
        });
    }

    let iv_vec = decode_strict_b64url(iv_b64, "iv")?;
    let nonce: [u8; NONCE_BYTES] =
        iv_vec
            .try_into()
            .map_err(|vec: Vec<u8>| CryptoError::MalformedSealedPayload {
                reason: format!("expected {NONCE_BYTES}-byte iv, got {} bytes", vec.len()),
            })?;

    let tag_vec = decode_strict_b64url(tag_b64, "tag")?;
    let tag: [u8; TAG_BYTES] =
        tag_vec
            .try_into()
            .map_err(|vec: Vec<u8>| CryptoError::MalformedSealedPayload {
                reason: format!("expected {TAG_BYTES}-byte tag, got {} bytes", vec.len()),
            })?;

    let ciphertext = if ct_b64.is_empty() {
        Vec::new()
    } else {
        decode_strict_b64url(ct_b64, "ciphertext")?
    };

    Ok(ParsedEnvelope {
        nonce,
        tag,
        ciphertext,
    })
}

fn decode_strict_b64url(input: &str, field: &'static str) -> Result<Vec<u8>, CryptoError> {
    if input.contains('=') {
        return Err(CryptoError::MalformedSealedPayload {
            reason: format!("{field} must use unpadded base64url"),
        });
    }
    URL_SAFE_NO_PAD
        .decode(input)
        .map_err(|err| CryptoError::MalformedSealedPayload {
            reason: format!("invalid base64url in {field}: {err}"),
        })
}

fn decode_base64_master_key(trimmed: &str) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    let has_std_chars = trimmed.contains('+') || trimmed.contains('/');
    let has_url_chars = trimmed.contains('-') || trimmed.contains('_');
    if has_std_chars && has_url_chars {
        return Err(CryptoError::InvalidMasterKey {
            reason: "mixed standard base64 and base64url alphabets".into(),
        });
    }

    let decoded = if trimmed.len() == 43 {
        if trimmed.contains('=') {
            return Err(CryptoError::InvalidMasterKey {
                reason: "unexpected '=' padding in 43-char base64 key".into(),
            });
        }
        if has_std_chars {
            STANDARD_NO_PAD.decode(trimmed)
        } else {
            URL_SAFE_NO_PAD.decode(trimmed)
        }
    } else {
        if !trimmed.ends_with('=') || trimmed[..43].contains('=') {
            return Err(CryptoError::InvalidMasterKey {
                reason: "44-char base64 key must end with a single '=' padding char".into(),
            });
        }
        if has_std_chars {
            STANDARD.decode(trimmed)
        } else {
            URL_SAFE.decode(trimmed)
        }
    };

    decoded
        .map(Zeroizing::new)
        .map_err(|err| CryptoError::InvalidMasterKey {
            reason: format!("invalid base64/base64url key: {err}"),
        })
}

fn read_key_file(path: &Path) -> Result<Option<Zeroizing<[u8; MASTER_KEY_BYTES]>>, CryptoError> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => Zeroizing::new(content),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(CryptoError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    if let Err(err) = tighten_private_file_permissions(path) {
        warn!(
            path = %path.display(),
            error = %err,
            "failed to tighten credential.key permissions to 0o600"
        );
    }

    let key = parse_master_key_bytes(&raw).map_err(|err| CryptoError::InvalidKeyFile {
        path: path.to_path_buf(),
        reason: err.to_string(),
    })?;
    Ok(Some(key))
}

fn validate_secret_slot_id(id: &str) -> Result<(), CryptoError> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(CryptoError::InvalidSecretSlotId { id: id.to_owned() });
    }
    Ok(())
}
