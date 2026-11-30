//! Idempotent RPC command receipts (`command_receipts`) with deduplication and conflict detection.

use pigcode_protocol::{CommandId, CommandReceipt};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{StorageError, StorageHandle, map_sqlite_err, now_utc_iso8601};

const ENVELOPE_MARKER_KEY: &str = "__pigcode_receipt_v1";
const ENVELOPE_FINGERPRINT_KEY: &str = "fingerprint";
const ENVELOPE_RESULT_KEY: &str = "result";

/// Outcome of attempting to persist an idempotent command receipt.
#[derive(Debug, Clone, PartialEq)]
pub enum ReceiptOutcome {
    /// First time this `command_id` was recorded.
    Recorded(CommandReceipt),
    /// Existing receipt matched the request fingerprint / payload and was replayed.
    Replayed(CommandReceipt),
}

impl ReceiptOutcome {
    /// Returns the underlying [`CommandReceipt`] regardless of whether it was newly recorded or replayed.
    #[must_use]
    pub fn into_receipt(self) -> CommandReceipt {
        match self {
            Self::Recorded(receipt) | Self::Replayed(receipt) => receipt,
        }
    }

    /// Returns a shared reference to the underlying [`CommandReceipt`].
    #[must_use]
    pub fn receipt(&self) -> &CommandReceipt {
        match self {
            Self::Recorded(receipt) | Self::Replayed(receipt) => receipt,
        }
    }
}

/// Result of pre-checking a `command_id` before executing a mutating RPC command.
#[derive(Debug, Clone, PartialEq)]
pub enum ReceiptLookup {
    /// No receipt exists yet for this `command_id`.
    Missing,
    /// Existing receipt matched and can be returned immediately without re-executing.
    Replayed(CommandReceipt),
}

struct StoredReceiptRow {
    receipt: CommandReceipt,
    fingerprint: Option<String>,
}

/// Computes a deterministic SHA-256 hex request fingerprint for `(method, params)`.
///
/// Recursively sorts JSON object keys so semantically identical parameter objects with
/// different field orderings always produce the same fingerprint.
#[must_use]
pub fn compute_request_fingerprint(method: &str, params: &Value) -> String {
    let canonical = canonicalize_json(params);
    let encoded = serde_json::to_string(&canonical).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(method.as_bytes());
    hasher.update([0u8]);
    hasher.update(encoded.as_bytes());
    hex::encode(hasher.finalize())
}

fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by_key(|(a, _)| *a);
            let mut sorted = Map::with_capacity(entries.len());
            for (k, v) in entries {
                sorted.insert(k.clone(), canonicalize_json(v));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

fn encode_stored_result(fingerprint: Option<&str>, result: &Value) -> Result<String, StorageError> {
    match fingerprint {
        Some(fp) => {
            let wrapped = json!({
                ENVELOPE_MARKER_KEY: true,
                ENVELOPE_FINGERPRINT_KEY: fp,
                ENVELOPE_RESULT_KEY: result,
            });
            Ok(serde_json::to_string(&wrapped)?)
        }
        None => Ok(serde_json::to_string(result)?),
    }
}

fn decode_stored_result(raw: &str) -> Result<(Option<String>, Value), StorageError> {
    let parsed: Value = serde_json::from_str(raw)?;
    if let Value::Object(ref obj) = parsed
        && obj.get(ENVELOPE_MARKER_KEY) == Some(&Value::Bool(true))
        && let Some(fp) = obj.get(ENVELOPE_FINGERPRINT_KEY).and_then(Value::as_str)
        && let Some(inner) = obj.get(ENVELOPE_RESULT_KEY)
    {
        return Ok((Some(fp.to_owned()), inner.clone()));
    }
    Ok((None, parsed))
}

fn load_receipt_row(
    conn: &Connection,
    command_id: &CommandId,
) -> Result<Option<StoredReceiptRow>, StorageError> {
    let row: Option<(String, String, String)> = conn
        .query_row(
            "SELECT command_id, result_json, created_at
             FROM command_receipts
             WHERE command_id = ?1",
            params![command_id.0],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    let Some((id, result_json, created_at)) = row else {
        return Ok(None);
    };

    let (fingerprint, result) = decode_stored_result(&result_json)?;
    Ok(Some(StoredReceiptRow {
        receipt: CommandReceipt {
            command_id: CommandId(id),
            created_at,
            result,
        },
        fingerprint,
    }))
}

pub(crate) fn get_command_receipt_conn(
    conn: &Connection,
    command_id: &CommandId,
) -> Result<Option<CommandReceipt>, StorageError> {
    Ok(load_receipt_row(conn, command_id)?.map(|row| row.receipt))
}

pub(crate) fn check_command_receipt_conn(
    conn: &Connection,
    command_id: &CommandId,
    request_fingerprint: Option<&str>,
) -> Result<ReceiptLookup, StorageError> {
    if command_id.0.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "command_id must not be empty".to_owned(),
        ));
    }

    let Some(existing) = load_receipt_row(conn, command_id)? else {
        return Ok(ReceiptLookup::Missing);
    };

    if let Some(incoming_fp) = request_fingerprint {
        match existing.fingerprint.as_deref() {
            Some(stored_fp) if stored_fp == incoming_fp => {
                Ok(ReceiptLookup::Replayed(existing.receipt))
            }
            _ => Err(StorageError::CommandIdConflict {
                command_id: command_id.clone(),
            }),
        }
    } else {
        Ok(ReceiptLookup::Replayed(existing.receipt))
    }
}

pub(crate) fn record_command_receipt_in_tx(
    tx: &Transaction<'_>,
    command_id: CommandId,
    request_fingerprint: Option<String>,
    result: Value,
    created_at: Option<String>,
) -> Result<ReceiptOutcome, StorageError> {
    if command_id.0.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "command_id must not be empty".to_owned(),
        ));
    }

    if let Some(existing) = load_receipt_row(tx, &command_id)? {
        let matches = match (
            existing.fingerprint.as_deref(),
            request_fingerprint.as_deref(),
        ) {
            (Some(a), Some(b)) => a == b,
            (None, None) => existing.receipt.result == result,
            (Some(_), None) | (None, Some(_)) => false,
        };
        if matches {
            return Ok(ReceiptOutcome::Replayed(existing.receipt));
        }
        return Err(StorageError::CommandIdConflict { command_id });
    }

    let ts = created_at.unwrap_or_else(now_utc_iso8601);
    let stored_json = encode_stored_result(request_fingerprint.as_deref(), &result)?;

    tx.execute(
        "INSERT INTO command_receipts (command_id, result_json, created_at)
         VALUES (?1, ?2, ?3)",
        params![command_id.0, stored_json, ts],
    )
    .map_err(|err| map_sqlite_err(err, "command_receipt"))?;

    Ok(ReceiptOutcome::Recorded(CommandReceipt {
        command_id,
        created_at: ts,
        result,
    }))
}

pub(crate) fn delete_command_receipt_conn(
    conn: &Connection,
    command_id: &CommandId,
) -> Result<bool, StorageError> {
    let affected = conn
        .execute(
            "DELETE FROM command_receipts WHERE command_id = ?1",
            params![command_id.0],
        )
        .map_err(|err| map_sqlite_err(err, "command_receipt"))?;
    Ok(affected > 0)
}

impl StorageHandle {
    /// Looks up a previously stored idempotent command receipt (for `command.receipt`).
    pub async fn get_command_receipt(
        &self,
        command_id: CommandId,
    ) -> Result<Option<CommandReceipt>, StorageError> {
        self.run(move |conn| get_command_receipt_conn(conn, &command_id))
            .await
    }

    /// Pre-checks a `command_id` against an optional request fingerprint before executing a command.
    ///
    /// Returns [`ReceiptLookup::Missing`] if unseen, [`ReceiptLookup::Replayed`] if identical, or
    /// [`StorageError::CommandIdConflict`] if the same `command_id` was used with different parameters.
    pub async fn check_command_receipt(
        &self,
        command_id: CommandId,
        request_fingerprint: Option<String>,
    ) -> Result<ReceiptLookup, StorageError> {
        self.run(move |conn| {
            check_command_receipt_conn(conn, &command_id, request_fingerprint.as_deref())
        })
        .await
    }

    /// Atomically records an idempotent command receipt, replays an identical retry, or rejects
    /// a conflicting reuse with [`StorageError::CommandIdConflict`].
    pub async fn record_command_receipt(
        &self,
        command_id: CommandId,
        request_fingerprint: Option<String>,
        result: Value,
    ) -> Result<ReceiptOutcome, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let outcome =
                record_command_receipt_in_tx(&tx, command_id, request_fingerprint, result, None)?;
            tx.commit()?;
            Ok(outcome)
        })
        .await
    }

    /// Deletes a command receipt by ID.
    pub async fn delete_command_receipt(
        &self,
        command_id: CommandId,
    ) -> Result<bool, StorageError> {
        self.run(move |conn| delete_command_receipt_conn(conn, &command_id))
            .await
    }
}
