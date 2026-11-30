//! JSON Schema registry and pure Dart 3 model exporter (populated in M1-03).

/// Returns the protocol version targeted by the schema exporter.
pub const fn schema_protocol_version() -> u32 {
    crate::PROTOCOL_VERSION
}
