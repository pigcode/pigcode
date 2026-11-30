use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::thread;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};
use pigcode_host::config::{
    ConfigError, ENV_DB_PATH, ENV_PROFILE_DIR, HostConfig, TargetPlatform, ensure_profile_dir,
    resolve_profile_dir_with, resolve_unix_socket_path_with_tmpdir, sha256_path_hex,
    windows_named_pipe_name,
};
use pigcode_host::crypto::{
    AgentSecretStore, CREDENTIAL_AAD, CryptoError, MasterKey, MasterKeySource, is_sealed_value,
};
use pigcode_host::lock::{
    HostLockGuard, LockAcquireOptions, LockError, read_lock_record, sysinfo_is_pid_alive,
};
use pigcode_host::settings::{RelayConnectionSetting, SettingsDocument, SettingsStore};
use pigcode_protocol::HostId;
use pigcode_protocol::admin::{HostLockRecord, UNIX_SOCK_MAX_PATH_BYTES};
use serde::{Deserialize, Serialize};
use serde_json::{Map, json};
use tempfile::TempDir;
use uuid::Uuid;

// Independent AES-256-GCM test vectors computed with Python `cryptography` (OpenSSL backend):
//   key   = 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f
//   nonce = a0a1a2a3a4a5a6a7a8a9aaab
//   aad   = b"pigcode.credential.v1"
const VECTOR_KEY_HEX: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
const VECTOR_NONCE: [u8; 12] = [
    0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xab,
];
const VECTOR_SEALED_ASCII: &str =
    "local:v1:oKGio6Slpqeoqaqr:QQXRBfEXEKMYLGENPgS3gg:lnEbTiqvZ5IQAOuyfle0sRvJNz3khg";
const VECTOR_SEALED_EMPTY: &str = "local:v1:oKGio6Slpqeoqaqr:hDqffLBiqpWrshqGmvFI5w:";
const VECTOR_SEALED_UTF8: &str =
    "local:v1:oKGio6Slpqeoqaqr:fwzpKW3iVv74V_FHBdVk_g:AqDRy9NM5zjPgwp9Kp1nRpUD3zE";

fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    move |key: &str| map.get(key).cloned()
}

fn leftover_temp_files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .expect("read_dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.contains(".tmp-") || name == ".host.lock.cleanup")
        })
        .collect()
}

#[test]
fn profile_dir_platform_rules_and_precedence() {
    let mac = resolve_profile_dir_with(
        None,
        TargetPlatform::MacOs,
        env_map(&[("HOME", "/Users/dev")]),
    )
    .expect("mac default");
    assert_eq!(
        mac,
        PathBuf::from("/Users/dev/Library/Application Support/Pigcode/profiles/desktop")
    );

    let linux = resolve_profile_dir_with(
        None,
        TargetPlatform::Linux,
        env_map(&[("HOME", "/home/dev")]),
    )
    .expect("linux default");
    assert_eq!(
        linux,
        PathBuf::from("/home/dev/.config/Pigcode/profiles/desktop")
    );

    let linux_xdg = resolve_profile_dir_with(
        None,
        TargetPlatform::Linux,
        env_map(&[("HOME", "/home/dev"), ("XDG_CONFIG_HOME", "/srv/xdg")]),
    )
    .expect("linux xdg");
    assert_eq!(
        linux_xdg,
        PathBuf::from("/srv/xdg/Pigcode/profiles/desktop")
    );

    // Relative XDG_CONFIG_HOME is ignored per XDG spec and falls back to ~/.config.
    let linux_rel_xdg = resolve_profile_dir_with(
        None,
        TargetPlatform::Linux,
        env_map(&[("HOME", "/home/dev"), ("XDG_CONFIG_HOME", "relative/xdg")]),
    )
    .expect("linux relative xdg fallback");
    assert_eq!(
        linux_rel_xdg,
        PathBuf::from("/home/dev/.config/Pigcode/profiles/desktop")
    );

    let windows = resolve_profile_dir_with(
        None,
        TargetPlatform::Windows,
        env_map(&[("APPDATA", r"C:\Users\dev\AppData\Roaming")]),
    )
    .expect("windows default");
    assert_eq!(
        windows,
        PathBuf::from(r"C:\Users\dev\AppData\Roaming")
            .join("Pigcode")
            .join("profiles")
            .join("desktop")
    );

    // Precedence: CLI > PIGCODE_PROFILE_DIR > platform default.
    let from_env = resolve_profile_dir_with(
        None,
        TargetPlatform::MacOs,
        env_map(&[
            ("HOME", "/Users/dev"),
            (ENV_PROFILE_DIR, "  /var/lib/pigcode-env  "),
        ]),
    )
    .expect("env override");
    assert_eq!(from_env, PathBuf::from("/var/lib/pigcode-env"));

    let from_cli = resolve_profile_dir_with(
        Some(Path::new("/opt/pigcode-cli")),
        TargetPlatform::MacOs,
        env_map(&[
            ("HOME", "/Users/dev"),
            (ENV_PROFILE_DIR, "/var/lib/pigcode-env"),
        ]),
    )
    .expect("cli override");
    assert_eq!(from_cli, PathBuf::from("/opt/pigcode-cli"));

    // Blank PIGCODE_PROFILE_DIR falls back to platform default.
    let blank_env = resolve_profile_dir_with(
        None,
        TargetPlatform::Linux,
        env_map(&[("HOME", "/home/dev"), (ENV_PROFILE_DIR, "   ")]),
    )
    .expect("blank env falls back");
    assert_eq!(
        blank_env,
        PathBuf::from("/home/dev/.config/Pigcode/profiles/desktop")
    );

    // Empty CLI override errors explicitly.
    assert!(matches!(
        resolve_profile_dir_with(Some(Path::new("")), TargetPlatform::MacOs, env_map(&[])),
        Err(ConfigError::EmptyProfileDir)
    ));

    // Missing base env errors cleanly.
    assert!(matches!(
        resolve_profile_dir_with(None, TargetPlatform::MacOs, env_map(&[])),
        Err(ConfigError::MissingBaseDir {
            platform: TargetPlatform::MacOs,
            env_var: "HOME"
        })
    ));
    assert!(matches!(
        resolve_profile_dir_with(None, TargetPlatform::Windows, env_map(&[])),
        Err(ConfigError::MissingBaseDir {
            platform: TargetPlatform::Windows,
            env_var: "APPDATA"
        })
    ));

    // HostConfig compatibility & PIGCODE_DB_PATH override.
    let default_cfg = HostConfig::local_default();
    assert_eq!(default_cfg.host_id, HostId("local".into()));
    assert_eq!(default_cfg.display_name, "Local Host");

    let resolved_cfg = HostConfig::resolve_with_env(
        Some(Path::new("/tmp/pigcode-profile")),
        TargetPlatform::Linux,
        env_map(&[(ENV_DB_PATH, "/tmp/custom-pigcode.db")]),
    )
    .expect("resolve config");
    assert_eq!(
        resolved_cfg.db_path(),
        PathBuf::from("/tmp/custom-pigcode.db")
    );
}

#[test]
fn unix_socket_short_path_fallback_and_windows_pipe_name() {
    let tmp = Path::new("/tmp");
    let uid = 501;

    // Exactly 96 bytes (`<dir>/host.sock`) stays in profileDir without fallback.
    let suffix_len = "/host.sock".len(); // 10 bytes
    let exact_dir = format!("/{}", "a".repeat(UNIX_SOCK_MAX_PATH_BYTES - suffix_len - 1));
    let exact_path = PathBuf::from(&exact_dir);
    assert_eq!(
        exact_path.join("host.sock").to_string_lossy().len(),
        UNIX_SOCK_MAX_PATH_BYTES
    );
    let exact_res = resolve_unix_socket_path_with_tmpdir(&exact_path, tmp, uid).expect("exact 96B");
    assert!(!exact_res.used_fallback);
    assert_eq!(exact_res.path, exact_path.join("host.sock"));

    // 97 bytes triggers fallback to `<tmpdir>/pigcode-<uid>/p-<sha256[:12]>.sock`.
    let long_dir = format!(
        "/{}/中文目录",
        "b".repeat(UNIX_SOCK_MAX_PATH_BYTES - suffix_len)
    );
    let long_path = PathBuf::from(&long_dir);
    assert!(long_path.join("host.sock").to_string_lossy().len() > UNIX_SOCK_MAX_PATH_BYTES);

    let fallback_res =
        resolve_unix_socket_path_with_tmpdir(&long_path, tmp, uid).expect("fallback >96B");
    assert!(fallback_res.used_fallback);
    let expected_hash = sha256_path_hex(&long_path);
    assert_eq!(
        fallback_res.path,
        tmp.join("pigcode-501")
            .join(format!("p-{}.sock", &expected_hash[..12]))
    );
    assert!(fallback_res.path.to_string_lossy().len() <= UNIX_SOCK_MAX_PATH_BYTES);

    // Even when TMPDIR itself is overly long, fallback drops back to `/tmp/pigcode-<uid>/...`.
    let huge_tmp = PathBuf::from(format!("/{}", "t".repeat(90)));
    let huge_tmp_res =
        resolve_unix_socket_path_with_tmpdir(&long_path, &huge_tmp, uid).expect("short /tmp");
    assert!(huge_tmp_res.used_fallback);
    assert!(huge_tmp_res.path.starts_with("/tmp/pigcode-501"));
    assert!(huge_tmp_res.path.to_string_lossy().len() <= UNIX_SOCK_MAX_PATH_BYTES);

    // Windows Named Pipe format uses first 16 hex chars of sha256(profileDir).
    assert_eq!(
        windows_named_pipe_name(&long_path),
        format!(r"\\.\pipe\pigcode-host-{}", &expected_hash[..16])
    );
}

#[cfg(unix)]
#[test]
fn unix_profile_dir_and_socket_dir_security_checks() {
    use pigcode_host::config::{
        PRIVATE_DIR_MODE, prepare_and_validate_unix_socket_dir,
        prepare_and_validate_unix_socket_dir_for_uid, resolve_admin_socket_endpoint,
        validate_unix_socket_dir_for_uid,
    };
    use std::os::unix::fs::{PermissionsExt, symlink};

    let tmp = TempDir::new().expect("tempdir");
    let profile_dir = tmp.path().join("nested").join("profile");
    ensure_profile_dir(&profile_dir).expect("create profile_dir");
    let mode = fs::metadata(&profile_dir)
        .expect("meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, PRIVATE_DIR_MODE);

    // Existing loose directory is tightened to 0o700.
    fs::set_permissions(&profile_dir, fs::Permissions::from_mode(0o755)).expect("loosen");
    ensure_profile_dir(&profile_dir).expect("tighten");
    assert_eq!(
        fs::metadata(&profile_dir)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777,
        PRIVATE_DIR_MODE
    );

    // Fresh socket fallback dir succeeds with 0o700 owned by current UID.
    let sock_dir = tmp.path().join("pigcode-safe");
    prepare_and_validate_unix_socket_dir(&sock_dir).expect("prepare safe socket dir");
    assert_eq!(
        fs::metadata(&sock_dir).expect("meta").permissions().mode() & 0o777,
        PRIVATE_DIR_MODE
    );

    // Wrong UID is rejected.
    let current_uid = rustix::process::getuid().as_raw();
    assert!(matches!(
        validate_unix_socket_dir_for_uid(&sock_dir, current_uid.wrapping_add(1)),
        Err(ConfigError::InsecureSocketDir { .. })
    ));

    // Loose permissions (0o755) on socket fallback dir are rejected.
    fs::set_permissions(&sock_dir, fs::Permissions::from_mode(0o755)).expect("chmod 755");
    assert!(matches!(
        prepare_and_validate_unix_socket_dir_for_uid(&sock_dir, current_uid),
        Err(ConfigError::InsecureSocketDir { .. })
    ));

    // Symlink at socket fallback dir path is rejected.
    let real_target = tmp.path().join("real-target");
    fs::create_dir(&real_target).expect("create target");
    fs::set_permissions(&real_target, fs::Permissions::from_mode(0o700)).expect("chmod 700");
    let sym_dir = tmp.path().join("pigcode-symlink");
    symlink(&real_target, &sym_dir).expect("create symlink");
    assert!(matches!(
        prepare_and_validate_unix_socket_dir(&sym_dir),
        Err(ConfigError::InsecureSocketDir { .. })
    ));

    // Regular file at socket fallback dir path is rejected.
    let file_path = tmp.path().join("not-a-dir");
    fs::write(&file_path, b"x").expect("write file");
    assert!(matches!(
        prepare_and_validate_unix_socket_dir(&file_path),
        Err(ConfigError::InsecureSocketDir { .. })
    ));

    // End-to-end >96B profileDir prepares the validated fallback dir under temp_dir.
    let deep_profile = tmp
        .path()
        .join("a".repeat(35))
        .join("b".repeat(35))
        .join("c".repeat(35));
    let endpoint = resolve_admin_socket_endpoint(&deep_profile).expect("resolve deep endpoint");
    match endpoint {
        pigcode_host::config::AdminSocketEndpoint::Unix {
            path,
            used_fallback,
        } => {
            assert!(used_fallback);
            assert!(path.to_string_lossy().len() <= UNIX_SOCK_MAX_PATH_BYTES);
            let parent = path.parent().expect("socket parent");
            assert_eq!(
                fs::metadata(parent)
                    .expect("parent meta")
                    .permissions()
                    .mode()
                    & 0o777,
                PRIVATE_DIR_MODE
            );
        }
        other => panic!("expected unix endpoint, got {other:?}"),
    }
}

#[test]
fn settings_atomic_save_and_corrupt_quarantine_recovery() {
    let tmp = TempDir::new().expect("tempdir");
    let store = SettingsStore::in_profile_dir(tmp.path());

    // Missing file returns empty document without error or backup.
    let initial = store.load().expect("load missing");
    assert!(initial.document.is_empty());
    assert!(initial.recovered_corrupt_path.is_none());

    // Save typed + raw entries atomically.
    let mut doc = SettingsDocument::new();
    doc.set_host_name("Studio Mac");
    doc.set_host_identity_sealed(VECTOR_SEALED_ASCII);
    doc.set_relay_connection(&RelayConnectionSetting {
        url: "wss://relay.example.com/ws/v1/connect".into(),
        sealed_token: VECTOR_SEALED_UTF8.into(),
        relay_revision: Some("rev-1".into()),
        extra: Map::new(),
    })
    .expect("set relay");
    doc.set_raw("futureFeature", json!({"enabled": true}));
    store.save(&doc).expect("save settings");

    assert!(leftover_temp_files(tmp.path()).is_empty());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(store.path())
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let reloaded = store.load().expect("reload settings");
    assert!(reloaded.recovered_corrupt_path.is_none());
    assert_eq!(
        reloaded.document.host_name().expect("name").as_deref(),
        Some("Studio Mac")
    );
    assert_eq!(
        reloaded
            .document
            .host_identity_sealed()
            .expect("identity")
            .as_deref(),
        Some(VECTOR_SEALED_ASCII)
    );
    let relay = reloaded
        .document
        .relay_connection()
        .expect("relay")
        .expect("some relay");
    assert_eq!(relay.url, "wss://relay.example.com/ws/v1/connect");
    assert_eq!(relay.sealed_token, VECTOR_SEALED_UTF8);
    assert_eq!(
        reloaded.document.get_raw("futureFeature"),
        Some(&json!({"enabled": true}))
    );

    // Corrupt JSON is quarantined as `settings.json.corrupt-<unix_ms>` and safely rebuilt as `{}`.
    let corrupt_bytes = b"{broken json: [1, 2";
    fs::write(store.path(), corrupt_bytes).expect("write corrupt");

    let recovered = store.load().expect("recover corrupt json");
    assert!(recovered.document.is_empty());
    let backup = recovered
        .recovered_corrupt_path
        .expect("expected corrupt backup path");
    assert!(
        backup
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.starts_with("settings.json.corrupt-"))
    );
    assert_eq!(fs::read(&backup).expect("read backup"), corrupt_bytes);
    assert_eq!(
        fs::read_to_string(store.path()).expect("rebuilt settings"),
        "{}\n"
    );

    // Next load succeeds cleanly with no recovery triggered.
    let clean = store.load().expect("clean load after recovery");
    assert!(clean.document.is_empty());
    assert!(clean.recovered_corrupt_path.is_none());

    // Non-object valid JSON (e.g., array) is also treated as corrupt and quarantined safely.
    fs::write(store.path(), b"[1, 2, 3]").expect("write array root");
    let recovered_array = store.load().expect("recover non-object root");
    assert!(recovered_array.document.is_empty());
    let array_backup = recovered_array
        .recovered_corrupt_path
        .expect("backup for array root");
    assert_ne!(array_backup, backup);
    assert_eq!(
        fs::read(&array_backup).expect("read array backup"),
        b"[1, 2, 3]"
    );
    assert!(leftover_temp_files(tmp.path()).is_empty());
}

#[test]
fn crypto_fixed_vectors_empty_plaintext_and_tamper_rejection() {
    let key = MasterKey::parse(VECTOR_KEY_HEX).expect("parse fixed hex key");

    // Debug representation must never leak key material.
    let dbg = format!("{key:?}");
    assert!(dbg.contains("[REDACTED]"));
    assert!(!dbg.contains("00010203"));

    // Independent fixed-key decryption vectors.
    assert_eq!(
        key.unseal_str(VECTOR_SEALED_ASCII)
            .expect("decrypt ascii vector")
            .as_str(),
        "pigcode-relay-token-v1"
    );
    assert_eq!(
        key.unseal_str(VECTOR_SEALED_EMPTY)
            .expect("decrypt empty vector")
            .as_str(),
        ""
    );
    assert_eq!(
        key.unseal_str(VECTOR_SEALED_UTF8)
            .expect("decrypt utf8 vector")
            .as_str(),
        "中文凭据-秘密!"
    );

    // Deterministic sealing matches independent OpenSSL vectors byte-for-byte.
    assert_eq!(
        key.seal_bytes_with_nonce_and_aad(b"pigcode-relay-token-v1", VECTOR_NONCE, CREDENTIAL_AAD)
            .expect("seal ascii"),
        VECTOR_SEALED_ASCII
    );
    assert_eq!(
        key.seal_bytes_with_nonce_and_aad(b"", VECTOR_NONCE, CREDENTIAL_AAD)
            .expect("seal empty"),
        VECTOR_SEALED_EMPTY
    );
    assert_eq!(
        key.seal_bytes_with_nonce_and_aad(
            "中文凭据-秘密!".as_bytes(),
            VECTOR_NONCE,
            CREDENTIAL_AAD
        )
        .expect("seal utf8"),
        VECTOR_SEALED_UTF8
    );

    // Empty plaintext random-nonce roundtrip.
    let sealed_empty_1 = key.seal_str("").expect("seal empty 1");
    let sealed_empty_2 = key.seal_str("").expect("seal empty 2");
    assert!(is_sealed_value(&sealed_empty_1));
    assert!(sealed_empty_1.ends_with(':'));
    assert_ne!(sealed_empty_1, sealed_empty_2);
    assert_eq!(
        key.unseal_str(&sealed_empty_1).expect("unseal 1").as_str(),
        ""
    );
    assert_eq!(
        key.unseal_str(&sealed_empty_2).expect("unseal 2").as_str(),
        ""
    );

    // Tampered AAD must be rejected.
    let wrong_aad_sealed = key
        .seal_bytes_with_nonce_and_aad(b"secret", VECTOR_NONCE, b"pigcode.credential.v2")
        .expect("seal wrong aad");
    assert!(matches!(
        key.unseal_bytes(&wrong_aad_sealed),
        Err(CryptoError::DecryptionFailed)
    ));
    assert!(matches!(
        key.unseal_bytes_with_aad(VECTOR_SEALED_ASCII, b"tampered-aad"),
        Err(CryptoError::DecryptionFailed)
    ));

    // Tampered tag must be rejected.
    let parts: Vec<&str> = VECTOR_SEALED_ASCII
        .strip_prefix("local:v1:")
        .expect("prefix")
        .split(':')
        .collect();
    let mut bad_tag = URL_SAFE_NO_PAD.decode(parts[1]).expect("decode tag");
    bad_tag[0] ^= 0x01;
    let tampered_tag = format!(
        "local:v1:{}:{}:{}",
        parts[0],
        URL_SAFE_NO_PAD.encode(&bad_tag),
        parts[2]
    );
    assert!(matches!(
        key.unseal_str(&tampered_tag),
        Err(CryptoError::DecryptionFailed)
    ));

    // Tampered ciphertext must be rejected.
    let mut bad_ct = URL_SAFE_NO_PAD.decode(parts[2]).expect("decode ct");
    bad_ct[0] ^= 0x80;
    let tampered_ct = format!(
        "local:v1:{}:{}:{}",
        parts[0],
        parts[1],
        URL_SAFE_NO_PAD.encode(&bad_ct)
    );
    assert!(matches!(
        key.unseal_str(&tampered_ct),
        Err(CryptoError::DecryptionFailed)
    ));

    // Tampered IV must be rejected.
    let mut bad_iv = URL_SAFE_NO_PAD.decode(parts[0]).expect("decode iv");
    bad_iv[11] ^= 0x01;
    let tampered_iv = format!(
        "local:v1:{}:{}:{}",
        URL_SAFE_NO_PAD.encode(&bad_iv),
        parts[1],
        parts[2]
    );
    assert!(matches!(
        key.unseal_str(&tampered_iv),
        Err(CryptoError::DecryptionFailed)
    ));

    // Wrong key must be rejected.
    let other_key = MasterKey::from_bytes([0x42; 32]);
    assert!(matches!(
        other_key.unseal_str(VECTOR_SEALED_ASCII),
        Err(CryptoError::DecryptionFailed)
    ));

    // Strict format & base64url validation.
    assert!(matches!(
        key.unseal_str("plaintext-token"),
        Err(CryptoError::UnsupportedFormat)
    ));
    assert!(matches!(
        key.unseal_str("local:v2:oKGio6Slpqeoqaqr:QQXRBfEXEKMYLGENPgS3gg:lnEb"),
        Err(CryptoError::UnsupportedFormat)
    ));
    assert!(matches!(
        key.unseal_str("local:v1:only-two:segments"),
        Err(CryptoError::MalformedSealedPayload { .. })
    ));
    assert!(matches!(
        key.unseal_str(&format!("{VECTOR_SEALED_ASCII}:extra")),
        Err(CryptoError::MalformedSealedPayload { .. })
    ));
    // Padded base64url (`==`) must be rejected.
    assert!(matches!(
        key.unseal_str(&format!(
            "local:v1:{}:{}==:{}",
            parts[0], parts[1], parts[2]
        )),
        Err(CryptoError::MalformedSealedPayload { .. })
    ));
    // Standard base64 (`+`/`/`) must be rejected inside local:v1: segments.
    let std_tag = STANDARD_NO_PAD.encode(
        URL_SAFE_NO_PAD
            .decode("fwzpKW3iVv74V_FHBdVk_g")
            .expect("decode utf8 tag"),
    );
    assert!(std_tag.contains('/'));
    assert!(matches!(
        key.unseal_str(&format!("local:v1:oKGio6Slpqeoqaqr:{std_tag}:")),
        Err(CryptoError::MalformedSealedPayload { .. })
    ));
    // Wrong IV length (11 bytes) rejected.
    let short_iv = URL_SAFE_NO_PAD.encode([1u8; 11]);
    assert!(matches!(
        key.unseal_str(&format!("local:v1:{short_iv}:{}:", parts[1])),
        Err(CryptoError::MalformedSealedPayload { .. })
    ));
}

#[test]
fn master_key_env_precedence_formats_and_invalid_env_never_falls_back() {
    let tmp = TempDir::new().expect("tempdir");

    // Auto-create credential.key first.
    let file_key = MasterKey::load_or_create_with_env(tmp.path(), None).expect("create file key");
    let key_path = tmp.path().join("credential.key");
    assert_eq!(file_key.source(), &MasterKeySource::File(key_path.clone()));

    let raw_file = fs::read_to_string(&key_path).expect("read credential.key");
    assert_eq!(raw_file.len(), 65);
    assert!(raw_file.ends_with('\n'));
    assert!(
        raw_file[..64]
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&key_path).expect("meta").permissions().mode() & 0o777,
            0o600
        );
        // Loose permission on existing file gets tightened back to 0o600 on load.
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644)).expect("loosen");
        let reloaded = MasterKey::load_or_create_with_env(tmp.path(), Some("   "))
            .expect("blank env falls through to file");
        assert_eq!(reloaded.as_bytes(), file_key.as_bytes());
        assert_eq!(
            fs::metadata(&key_path).expect("meta").permissions().mode() & 0o777,
            0o600
        );
    }

    // Invalid PIGCODE_CREDENTIAL_KEY MUST fail immediately even though credential.key exists!
    for invalid in [
        "not-a-valid-key",
        "00112233",
        &"g".repeat(64),
        &format!("{}=", "A".repeat(42)), // 43 chars with '='
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA+", // 44 chars not ending in '='
        "+++---_____________________________________=", // mixed std & url alphabets
    ] {
        let result = MasterKey::load_or_create_with_env(tmp.path(), Some(invalid));
        assert!(
            matches!(result, Err(CryptoError::InvalidEnvMasterKey { .. })),
            "expected InvalidEnvMasterKey for `{invalid}`, got {result:?}"
        );
    }

    // Valid env formats (64 hex, 43/44 std base64, 43/44 base64url) override credential.key.
    let expected_bytes = [0xFBu8; 32]; // produces both '/' and '+' in standard base64, '_' and '-' in base64url
    let hex_upper = hex::encode_upper(expected_bytes);
    let b64_std_pad = STANDARD.encode(expected_bytes);
    let b64_std_nopad = STANDARD_NO_PAD.encode(expected_bytes);
    let b64_url_pad = URL_SAFE.encode(expected_bytes);
    let b64_url_nopad = URL_SAFE_NO_PAD.encode(expected_bytes);

    for candidate in [
        format!("  {hex_upper}\n"),
        b64_std_pad,
        b64_std_nopad,
        b64_url_pad,
        b64_url_nopad,
    ] {
        let env_key = MasterKey::load_or_create_with_env(tmp.path(), Some(&candidate))
            .unwrap_or_else(|err| panic!("failed to accept valid env key `{candidate}`: {err}"));
        assert_eq!(env_key.source(), &MasterKeySource::Env);
        assert_eq!(env_key.as_bytes(), &expected_bytes);
    }
}

#[test]
fn concurrent_credential_key_creation_converges_to_single_key() {
    let tmp = TempDir::new().expect("tempdir");
    let profile_dir = Arc::new(tmp.path().join("concurrent-profile"));
    let thread_count = 16;
    let barrier = Arc::new(Barrier::new(thread_count));

    let mut handles = Vec::with_capacity(thread_count);
    for _ in 0..thread_count {
        let dir = Arc::clone(&profile_dir);
        let b = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            b.wait();
            let key = MasterKey::load_or_create_with_env(&dir, None).expect("load_or_create");
            *key.as_bytes()
        }));
    }

    let keys: Vec<[u8; 32]> = handles
        .into_iter()
        .map(|h| h.join().expect("thread join"))
        .collect();
    let first = keys[0];
    assert!(keys.iter().all(|k| *k == first));
    assert!(leftover_temp_files(&profile_dir).is_empty());

    let disk_content = fs::read_to_string(profile_dir.join("credential.key")).expect("read key");
    assert_eq!(disk_content, format!("{}\n", hex::encode(first)));
}

#[test]
fn agent_secret_slots_seal_unseal_delete_and_block_traversal() {
    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct ApiSecret {
        api_key: String,
        org_id: String,
    }

    let tmp = TempDir::new().expect("tempdir");
    let key = MasterKey::parse(VECTOR_KEY_HEX).expect("key");
    let store = AgentSecretStore::in_profile_dir(tmp.path(), key);

    let slot_id = Uuid::new_v4().to_string();
    assert!(store.unseal_slot_str(&slot_id).expect("missing").is_none());

    let secret = ApiSecret {
        api_key: "sk-ant-test-secret-value".into(),
        org_id: "org_123".into(),
    };
    let path = store
        .seal_slot_json(&slot_id, &secret)
        .expect("seal json secret");
    assert_eq!(
        path,
        tmp.path().join("agents").join(".secrets").join(&slot_id)
    );

    let raw_on_disk = fs::read_to_string(&path).expect("read sealed slot");
    assert!(is_sealed_value(raw_on_disk.trim()));
    assert!(!raw_on_disk.contains("sk-ant-test-secret-value"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).expect("meta").permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(store.secrets_dir())
                .expect("dir meta")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }

    let decoded: ApiSecret = store
        .unseal_slot_json(&slot_id)
        .expect("unseal json")
        .expect("present");
    assert_eq!(decoded, secret);

    assert!(store.delete_slot(&slot_id).expect("delete first"));
    assert!(!store.delete_slot(&slot_id).expect("delete second"));
    assert!(store.unseal_slot(&slot_id).expect("after delete").is_none());

    // Path traversal and illegal IDs must be rejected.
    for bad_id in [
        "",
        ".",
        "..",
        "../escape",
        "a/b",
        "a\\b",
        "foo.bar",
        "id with space",
    ] {
        assert!(matches!(
            store.seal_slot_str(bad_id, "x"),
            Err(CryptoError::InvalidSecretSlotId { .. })
        ));
    }
}

#[test]
fn concurrent_host_lock_acquisition_allows_exactly_one_winner() {
    let tmp = TempDir::new().expect("tempdir");
    let profile_dir = Arc::new(tmp.path().join("lock-race"));
    let thread_count = 16;
    let barrier = Arc::new(Barrier::new(thread_count));

    let mut handles = Vec::with_capacity(thread_count);
    for idx in 0..thread_count {
        let dir = Arc::clone(&profile_dir);
        let b = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            b.wait();
            let opts = LockAcquireOptions::new(
                "headless",
                dir.join(format!("nonexistent-{idx}.sock"))
                    .to_string_lossy()
                    .into_owned(),
            );
            HostLockGuard::acquire(&dir, opts)
        }));
    }

    let mut winners = Vec::new();
    let mut losers = Vec::new();
    for handle in handles {
        match handle.join().expect("thread join") {
            Ok(guard) => winners.push(guard),
            Err(LockError::AlreadyLocked { existing }) => losers.push(*existing),
            Err(other) => panic!("unexpected lock error: {other:?}"),
        }
    }

    assert_eq!(winners.len(), 1, "exactly one contender must win host.lock");
    assert_eq!(losers.len(), thread_count - 1);

    let winner = winners.pop().expect("winner");
    let winner_id = winner.record().instance_id.clone();
    assert!(losers.iter().all(|rec| rec.instance_id == winner_id));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(winner.lock_path())
                .expect("meta")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    assert!(leftover_temp_files(&profile_dir).is_empty());

    // Dropping the winner cleans up host.lock and allows a subsequent lock.
    drop(winner);
    assert!(!profile_dir.join("host.lock").exists());

    let next_guard = HostLockGuard::acquire(
        &profile_dir,
        LockAcquireOptions::new("desktop", "/tmp/does-not-exist.sock"),
    )
    .expect("acquire after drop");
    assert_eq!(next_guard.record().runtime, "desktop");
    next_guard.release().expect("explicit release");
    assert!(!profile_dir.join("host.lock").exists());
}

#[test]
fn host_lock_grace_window_pid_reuse_stale_recovery_and_safe_drop() {
    let tmp = TempDir::new().expect("tempdir");
    let profile_dir = tmp.path();
    let lock_path = profile_dir.join("host.lock");
    let dead_socket = profile_dir
        .join("missing.sock")
        .to_string_lossy()
        .into_owned();

    // 1. Within 15s grace window with alive PID (current process) -> MUST block acquisition.
    let recent_live_pid = HostLockRecord {
        pid: std::process::id(),
        instance_id: "inst-starting".into(),
        runtime: "headless".into(),
        socket_path: dead_socket.clone(),
        started_at: (Utc::now() - ChronoDuration::seconds(3))
            .to_rfc3339_opts(SecondsFormat::Millis, true),
        version: "0.1.0".into(),
    };
    fs::write(
        &lock_path,
        serde_json::to_vec_pretty(&recent_live_pid).expect("json"),
    )
    .expect("write lock");

    let blocked = HostLockGuard::acquire(
        profile_dir,
        LockAcquireOptions::new("headless", &dead_socket),
    )
    .expect_err("recent alive pid within 15s grace window must block");
    match blocked {
        LockError::AlreadyLocked { existing } => {
            assert_eq!(existing.instance_id, "inst-starting");
        }
        other => panic!("expected AlreadyLocked, got {other:?}"),
    }

    // 2. Outside 15s grace window (20s ago) with unreachable socket -> MUST treat as STALE even
    //    though PID is alive (prevents PID-reuse deadlock).
    let expired_grace_same_pid = HostLockRecord {
        pid: std::process::id(),
        instance_id: "inst-pid-reused".into(),
        runtime: "headless".into(),
        socket_path: dead_socket.clone(),
        started_at: (Utc::now() - ChronoDuration::seconds(20))
            .to_rfc3339_opts(SecondsFormat::Millis, true),
        version: "0.1.0".into(),
    };
    fs::write(
        &lock_path,
        serde_json::to_vec_pretty(&expired_grace_same_pid).expect("json"),
    )
    .expect("write expired lock");

    let recovered_guard = HostLockGuard::acquire(
        profile_dir,
        LockAcquireOptions::new("headless", &dead_socket),
    )
    .expect("expired grace window with dead socket must recover stale lock");
    assert_ne!(recovered_guard.record().instance_id, "inst-pid-reused");
    drop(recovered_guard);

    // 3. Within 15s grace window with a DEAD PID -> MUST treat as STALE and recover.
    let dead_pid = find_dead_pid();
    assert!(!sysinfo_is_pid_alive(dead_pid));
    let recent_dead_pid = HostLockRecord {
        pid: dead_pid,
        instance_id: "inst-crashed-early".into(),
        runtime: "headless".into(),
        socket_path: dead_socket.clone(),
        started_at: (Utc::now() - ChronoDuration::seconds(1))
            .to_rfc3339_opts(SecondsFormat::Millis, true),
        version: "0.1.0".into(),
    };
    fs::write(
        &lock_path,
        serde_json::to_vec_pretty(&recent_dead_pid).expect("json"),
    )
    .expect("write dead pid lock");

    let after_dead_pid = HostLockGuard::acquire(
        profile_dir,
        LockAcquireOptions::new("headless", &dead_socket),
    )
    .expect("dead pid inside grace window must be cleaned up");
    assert_ne!(after_dead_pid.record().instance_id, "inst-crashed-early");
    drop(after_dead_pid);

    // 4. Corrupt host.lock JSON is automatically cleaned up and replaced.
    fs::write(&lock_path, b"{corrupt lock file").expect("write corrupt lock");
    let guard_a = HostLockGuard::acquire(
        profile_dir,
        LockAcquireOptions::new("headless", &dead_socket),
    )
    .expect("corrupt host.lock must recover");
    let guard_a_id = guard_a.record().instance_id.clone();

    // 5. Drop must ONLY delete host.lock if on-disk instanceId matches; if replaced by another
    //    instanceId, dropping guard_a must leave the newer lock intact.
    let foreign_record = HostLockRecord {
        pid: std::process::id(),
        instance_id: "inst-foreign-owner".into(),
        runtime: "desktop".into(),
        socket_path: dead_socket,
        started_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        version: "0.1.0".into(),
    };
    assert_ne!(foreign_record.instance_id, guard_a_id);
    fs::write(
        &lock_path,
        serde_json::to_vec_pretty(&foreign_record).expect("json"),
    )
    .expect("overwrite lock with foreign owner");

    drop(guard_a);
    let remaining = read_lock_record(profile_dir)
        .expect("read remaining lock")
        .expect("foreign lock must remain intact");
    assert_eq!(remaining.instance_id, "inst-foreign-owner");
}

#[test]
fn concurrent_stale_lock_recovery_never_unlinks_new_winner() {
    let tmp = TempDir::new().expect("tempdir");
    let profile_dir = Arc::new(tmp.path().join("stale-race"));
    ensure_profile_dir(&profile_dir).expect("mkdir");

    let stale = HostLockRecord {
        pid: find_dead_pid(),
        instance_id: "inst-stale".into(),
        runtime: "headless".into(),
        socket_path: profile_dir.join("dead.sock").to_string_lossy().into_owned(),
        started_at: (Utc::now() - ChronoDuration::seconds(60))
            .to_rfc3339_opts(SecondsFormat::Millis, true),
        version: "0.1.0".into(),
    };
    fs::write(
        profile_dir.join("host.lock"),
        serde_json::to_vec_pretty(&stale).expect("json"),
    )
    .expect("write stale");

    let thread_count = 12;
    let barrier = Arc::new(Barrier::new(thread_count));
    let mut handles = Vec::with_capacity(thread_count);
    for _ in 0..thread_count {
        let dir = Arc::clone(&profile_dir);
        let b = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            b.wait();
            HostLockGuard::acquire(
                &dir,
                LockAcquireOptions::new("headless", dir.join("dead.sock").to_string_lossy()),
            )
        }));
    }

    let mut winners = Vec::new();
    let mut losers = 0usize;
    for h in handles {
        match h.join().expect("join") {
            Ok(guard) => winners.push(guard),
            Err(LockError::AlreadyLocked { .. }) => losers += 1,
            Err(other) => panic!("unexpected error during stale lock race: {other:?}"),
        }
    }

    assert_eq!(winners.len(), 1);
    assert_eq!(losers, thread_count - 1);
    let winner = winners.pop().expect("winner");
    let on_disk = read_lock_record(&profile_dir)
        .expect("read")
        .expect("winner lock must still exist on disk");
    assert_eq!(on_disk.instance_id, winner.record().instance_id);
    drop(winner);
    assert!(leftover_temp_files(&profile_dir).is_empty());
}

#[cfg(unix)]
#[test]
fn host_lock_probes_live_admin_socket_even_past_grace_window() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    use pigcode_protocol::admin::{AdminRequest, AdminResponse, admin_methods};

    let tmp = TempDir::new().expect("tempdir");
    let sock_path = tmp.path().join("host.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind unix socket");

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept probe");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        let mut line = String::new();
        {
            let mut reader = BufReader::new(&stream);
            reader.read_line(&mut line).expect("read request");
        }
        let req: AdminRequest = serde_json::from_str(line.trim()).expect("parse AdminRequest");
        assert_eq!(req.method, admin_methods::HOST_STATUS);

        let resp = AdminResponse::ok(
            req.id,
            json!({
                "hostId": "local",
                "runtime": "desktop",
            }),
        );
        let mut encoded = serde_json::to_vec(&resp).expect("serialize AdminResponse");
        encoded.push(b'\n');
        stream.write_all(&encoded).expect("write response");
        stream.flush().expect("flush");
    });

    // Lock is 120s old (>15s grace) and has a dead PID, yet socket responds `ok: true` to
    // `host.status` -> MUST recognize as a live cross-runtime host!
    let existing_record = HostLockRecord {
        pid: find_dead_pid(),
        instance_id: "inst-live-desktop".into(),
        runtime: "desktop".into(),
        socket_path: sock_path.to_string_lossy().into_owned(),
        started_at: (Utc::now() - ChronoDuration::seconds(120))
            .to_rfc3339_opts(SecondsFormat::Millis, true),
        version: "0.1.0".into(),
    };
    fs::write(
        tmp.path().join("host.lock"),
        serde_json::to_vec_pretty(&existing_record).expect("json"),
    )
    .expect("write lock");

    let err = HostLockGuard::acquire(
        tmp.path(),
        LockAcquireOptions::new("headless", sock_path.to_string_lossy()),
    )
    .expect_err("live host.status socket must block new host");

    match err {
        LockError::AlreadyLocked { existing } => {
            assert_eq!(existing.instance_id, "inst-live-desktop");
            assert_eq!(existing.runtime, "desktop");
        }
        other => panic!("expected AlreadyLocked, got {other:?}"),
    }

    server.join().expect("server thread");
}

fn find_dead_pid() -> u32 {
    #[cfg(unix)]
    {
        if let Ok(mut child) = std::process::Command::new("/usr/bin/true").spawn() {
            let pid = child.id();
            if child.wait().is_ok() && !sysinfo_is_pid_alive(pid) {
                return pid;
            }
        }
    }
    // Fallback to a high unused PID if spawning `/usr/bin/true` isn't available.
    for candidate in (90_000..u32::MAX).step_by(997) {
        if !sysinfo_is_pid_alive(candidate) {
            return candidate;
        }
    }
    u32::MAX - 1
}
