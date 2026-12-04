//! Bidirectional 9-byte 64 KiB Noise frame fragmentation and reassembly.

use serde::Serialize;
use thiserror::Error;

use crate::domain::DeviceRole;
use crate::{FRAGMENT_HEADER_BYTES, MAX_FRAGMENT_CHUNK_BYTES, MAX_NOISE_PLAINTEXT_BYTES};

/// Leading marker byte distinguishing a 9-byte fragmented frame from raw UTF-8 JSON.
pub const FRAGMENT_MARKER: u8 = 0x00;

/// Cap on initial pre-allocation when receiving a fragmented message's first chunk,
/// preventing memory exhaustion from a forged large `total_length`.
const INITIAL_REASSEMBLY_CAPACITY_CAP: usize = 256 * 1024;

/// Errors produced during frame encoding or reassembly.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FramingError {
    #[error("message payload must not be empty")]
    EmptyMessage,
    #[error("message length {len} exceeds maximum allowed {max} bytes")]
    MessageTooLarge { len: usize, max: usize },
    #[error("single-frame plaintext must not start with 0x00 fragment marker")]
    InvalidSingleFramePrefix,
    #[error("incoming noise frame must not be empty")]
    EmptyFrame,
    #[error("incoming noise frame length {len} exceeds max plaintext {max} bytes")]
    FrameTooLarge { len: usize, max: usize },
    #[error("fragment frame too short: expected > {FRAGMENT_HEADER_BYTES} bytes, got {len}")]
    MalformedFragmentHeader { len: usize },
    #[error("fragment total_length {total_length} outside valid range 1..={max}")]
    InvalidTotalLength { total_length: usize, max: usize },
    #[error("fragment slice [{offset}..+{chunk_len}] exceeds total_length {total_length}")]
    FragmentOutOfBounds {
        offset: usize,
        chunk_len: usize,
        total_length: usize,
    },
    #[error("unexpected fragment offset: expected {expected}, got {actual}")]
    UnexpectedOffset { expected: usize, actual: usize },
    #[error("interleaved non-fragment frame received while fragment reassembly is in progress")]
    InterleavedFrame,
    #[error(
        "interleaved fragment stream: expected total_length {expected_total}, got {actual_total}"
    )]
    InterleavedFragment {
        expected_total: usize,
        actual_total: usize,
    },
    #[error("failed to serialize JSON message for framing: {0}")]
    Json(String),
}

/// Encodes a logical message into one raw plaintext frame (`<= 65_519 B`) or a sequence of
/// 9-byte-prefixed fragment frames (`[0x00] || u32_be(total_length) || u32_be(offset) || chunk`).
pub fn encode_frames(
    payload: &[u8],
    max_message_bytes: usize,
) -> Result<Vec<Vec<u8>>, FramingError> {
    if payload.is_empty() {
        return Err(FramingError::EmptyMessage);
    }
    if payload.len() > max_message_bytes {
        return Err(FramingError::MessageTooLarge {
            len: payload.len(),
            max: max_message_bytes,
        });
    }

    if payload.len() <= MAX_NOISE_PLAINTEXT_BYTES {
        if payload[0] == FRAGMENT_MARKER {
            return Err(FramingError::InvalidSingleFramePrefix);
        }
        return Ok(vec![payload.to_vec()]);
    }

    let total_len_u32 =
        u32::try_from(payload.len()).map_err(|_| FramingError::MessageTooLarge {
            len: payload.len(),
            max: max_message_bytes,
        })?;

    let mut frames = Vec::with_capacity(payload.len().div_ceil(MAX_FRAGMENT_CHUNK_BYTES));
    let mut offset: usize = 0;
    while offset < payload.len() {
        let end = (offset + MAX_FRAGMENT_CHUNK_BYTES).min(payload.len());
        let chunk = &payload[offset..end];
        let offset_u32 = u32::try_from(offset).map_err(|_| FramingError::MessageTooLarge {
            len: payload.len(),
            max: max_message_bytes,
        })?;

        let mut frame = Vec::with_capacity(FRAGMENT_HEADER_BYTES + chunk.len());
        frame.push(FRAGMENT_MARKER);
        frame.extend_from_slice(&total_len_u32.to_be_bytes());
        frame.extend_from_slice(&offset_u32.to_be_bytes());
        frame.extend_from_slice(chunk);
        frames.push(frame);

        offset = end;
    }

    Ok(frames)
}

/// Encodes a logical message enforcing the target [`DeviceRole`] size limit.
pub fn encode_frames_for_role(
    payload: &[u8],
    role: DeviceRole,
) -> Result<Vec<Vec<u8>>, FramingError> {
    encode_frames(payload, role.max_message_bytes())
}

/// Serializes `value` as compact UTF-8 JSON and splits it into Noise plaintext frames for `role`.
pub fn encode_json_for_role<T: Serialize>(
    value: &T,
    role: DeviceRole,
) -> Result<Vec<Vec<u8>>, FramingError> {
    let bytes = serde_json::to_vec(value).map_err(|err| FramingError::Json(err.to_string()))?;
    encode_frames_for_role(&bytes, role)
}

#[derive(Debug)]
struct FragmentBuffer {
    total_length: usize,
    buffer: Vec<u8>,
}

/// Stateful non-interleaving reassembler for incoming Noise plaintext frames.
#[derive(Debug)]
pub struct FrameReassembler {
    max_message_bytes: usize,
    in_progress: Option<FragmentBuffer>,
}

impl FrameReassembler {
    /// Creates a reassembler enforcing `max_message_bytes`.
    #[must_use]
    pub const fn new(max_message_bytes: usize) -> Self {
        Self {
            max_message_bytes,
            in_progress: None,
        }
    }

    /// Creates a reassembler using the canonical limit for `role` (`257 KiB` Mobile, `16 MiB` Desktop).
    #[must_use]
    pub const fn for_role(role: DeviceRole) -> Self {
        Self::new(role.max_message_bytes())
    }

    /// Returns `true` when waiting for additional fragments of an in-flight message.
    #[must_use]
    pub const fn is_in_progress(&self) -> bool {
        self.in_progress.is_some()
    }

    /// Clears any in-progress fragment buffer.
    pub fn reset(&mut self) {
        self.in_progress = None;
    }

    /// Feeds one decrypted Noise plaintext frame into the reassembler.
    ///
    /// On any protocol error, in-progress state is cleared and callers must close the connection.
    pub fn push_frame(&mut self, frame: &[u8]) -> Result<Option<Vec<u8>>, FramingError> {
        let result = self.push_frame_inner(frame);
        if result.is_err() {
            self.in_progress = None;
        }
        result
    }

    fn push_frame_inner(&mut self, frame: &[u8]) -> Result<Option<Vec<u8>>, FramingError> {
        if frame.is_empty() {
            return Err(FramingError::EmptyFrame);
        }
        if frame.len() > MAX_NOISE_PLAINTEXT_BYTES {
            return Err(FramingError::FrameTooLarge {
                len: frame.len(),
                max: MAX_NOISE_PLAINTEXT_BYTES,
            });
        }

        if frame[0] != FRAGMENT_MARKER {
            if self.in_progress.is_some() {
                return Err(FramingError::InterleavedFrame);
            }
            if frame.len() > self.max_message_bytes {
                return Err(FramingError::MessageTooLarge {
                    len: frame.len(),
                    max: self.max_message_bytes,
                });
            }
            return Ok(Some(frame.to_vec()));
        }

        if frame.len() <= FRAGMENT_HEADER_BYTES {
            return Err(FramingError::MalformedFragmentHeader { len: frame.len() });
        }

        let total_length = u32::from_be_bytes([frame[1], frame[2], frame[3], frame[4]]) as usize;
        let offset = u32::from_be_bytes([frame[5], frame[6], frame[7], frame[8]]) as usize;
        let chunk = &frame[FRAGMENT_HEADER_BYTES..];

        if total_length == 0 || total_length > self.max_message_bytes {
            return Err(FramingError::InvalidTotalLength {
                total_length,
                max: self.max_message_bytes,
            });
        }

        let end = offset
            .checked_add(chunk.len())
            .ok_or(FramingError::FragmentOutOfBounds {
                offset,
                chunk_len: chunk.len(),
                total_length,
            })?;
        if end > total_length {
            return Err(FramingError::FragmentOutOfBounds {
                offset,
                chunk_len: chunk.len(),
                total_length,
            });
        }

        match self.in_progress.as_mut() {
            None => {
                if offset != 0 {
                    return Err(FramingError::UnexpectedOffset {
                        expected: 0,
                        actual: offset,
                    });
                }
                let initial_cap = total_length
                    .min(INITIAL_REASSEMBLY_CAPACITY_CAP)
                    .max(chunk.len());
                let mut buffer = Vec::with_capacity(initial_cap);
                buffer.extend_from_slice(chunk);
                if buffer.len() == total_length {
                    Ok(Some(buffer))
                } else {
                    self.in_progress = Some(FragmentBuffer {
                        total_length,
                        buffer,
                    });
                    Ok(None)
                }
            }
            Some(state) => {
                if total_length != state.total_length {
                    return Err(FramingError::InterleavedFragment {
                        expected_total: state.total_length,
                        actual_total: total_length,
                    });
                }
                let expected_offset = state.buffer.len();
                if offset != expected_offset {
                    return Err(FramingError::UnexpectedOffset {
                        expected: expected_offset,
                        actual: offset,
                    });
                }
                state.buffer.extend_from_slice(chunk);
                if state.buffer.len() == state.total_length {
                    let completed = self
                        .in_progress
                        .take()
                        .map(|s| s.buffer)
                        .expect("in_progress checked as Some");
                    Ok(Some(completed))
                } else {
                    Ok(None)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DESKTOP_MAX_MESSAGE_BYTES, MOBILE_MAX_MESSAGE_BYTES};

    #[test]
    fn exact_65519_byte_message_uses_single_frame() {
        let mut payload = vec![b'x'; MAX_NOISE_PLAINTEXT_BYTES];
        payload[0] = b'{';
        payload[MAX_NOISE_PLAINTEXT_BYTES - 1] = b'}';

        let frames = encode_frames_for_role(&payload, DeviceRole::Mobile).expect("encode");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].len(), MAX_NOISE_PLAINTEXT_BYTES);
        assert_ne!(frames[0][0], FRAGMENT_MARKER);

        let mut reassembler = FrameReassembler::for_role(DeviceRole::Mobile);
        let decoded = reassembler
            .push_frame(&frames[0])
            .expect("reassemble")
            .expect("complete");
        assert_eq!(decoded, payload);
        assert!(!reassembler.is_in_progress());
    }

    #[test]
    fn message_65520_bytes_fragments_at_65510_chunk_boundary() {
        let len = MAX_NOISE_PLAINTEXT_BYTES + 1; // 65_520 B
        let mut payload = vec![b'a'; len];
        payload[0] = b'{';
        payload[len - 1] = b'}';

        let frames = encode_frames_for_role(&payload, DeviceRole::Mobile).expect("encode");
        assert_eq!(frames.len(), 2);
        // Frame 0: 9B header + 65_510B chunk = 65_519B exact plaintext ceiling.
        assert_eq!(frames[0].len(), MAX_NOISE_PLAINTEXT_BYTES);
        assert_eq!(frames[0][0], FRAGMENT_MARKER);
        assert_eq!(&frames[0][1..5], &(len as u32).to_be_bytes());
        assert_eq!(&frames[0][5..9], &0u32.to_be_bytes());
        // Frame 1: 9B header + 10B remaining chunk = 19B.
        assert_eq!(frames[1].len(), FRAGMENT_HEADER_BYTES + 10);
        assert_eq!(
            &frames[1][5..9],
            &(MAX_FRAGMENT_CHUNK_BYTES as u32).to_be_bytes()
        );

        let mut reassembler = FrameReassembler::for_role(DeviceRole::Mobile);
        assert_eq!(reassembler.push_frame(&frames[0]).expect("f0"), None);
        assert!(reassembler.is_in_progress());
        let decoded = reassembler
            .push_frame(&frames[1])
            .expect("f1")
            .expect("complete");
        assert_eq!(decoded, payload);
        assert!(!reassembler.is_in_progress());
    }

    #[test]
    fn enforces_role_message_limits_mobile_vs_desktop() {
        let mobile_ok = vec![b'm'; MOBILE_MAX_MESSAGE_BYTES];
        let frames = encode_frames_for_role(&mobile_ok, DeviceRole::Mobile).expect("mobile ok");
        assert_eq!(
            frames.len(),
            MOBILE_MAX_MESSAGE_BYTES.div_ceil(MAX_FRAGMENT_CHUNK_BYTES)
        );
        let mut mobile_rx = FrameReassembler::for_role(DeviceRole::Mobile);
        let mut out = None;
        for f in &frames {
            out = mobile_rx.push_frame(f).expect("push");
        }
        assert_eq!(out.expect("complete").len(), MOBILE_MAX_MESSAGE_BYTES);

        let mobile_over = vec![b'm'; MOBILE_MAX_MESSAGE_BYTES + 1];
        assert!(matches!(
            encode_frames_for_role(&mobile_over, DeviceRole::Mobile),
            Err(FramingError::MessageTooLarge { .. })
        ));
        // Feeding an over-limit forged fragment header must fail immediately without pre-allocating.
        let mut forged = Vec::with_capacity(FRAGMENT_HEADER_BYTES + 16);
        forged.push(FRAGMENT_MARKER);
        forged.extend_from_slice(&((MOBILE_MAX_MESSAGE_BYTES + 1) as u32).to_be_bytes());
        forged.extend_from_slice(&0u32.to_be_bytes());
        forged.extend_from_slice(&[b'x'; 16]);
        assert!(matches!(
            mobile_rx.push_frame(&forged),
            Err(FramingError::InvalidTotalLength { .. })
        ));

        let desktop_over = vec![b'd'; DESKTOP_MAX_MESSAGE_BYTES + 1];
        assert!(matches!(
            encode_frames_for_role(&desktop_over, DeviceRole::Desktop),
            Err(FramingError::MessageTooLarge { .. })
        ));
    }

    #[test]
    fn rejects_interleaving_bad_offsets_and_malformed_fragments() {
        let payload = vec![b'z'; MAX_NOISE_PLAINTEXT_BYTES + 100];
        let frames = encode_frames_for_role(&payload, DeviceRole::Mobile).expect("encode");

        // Interleaved single frame during fragment reassembly.
        let mut rx = FrameReassembler::for_role(DeviceRole::Mobile);
        assert_eq!(rx.push_frame(&frames[0]).expect("f0"), None);
        assert!(matches!(
            rx.push_frame(b"{\"jsonrpc\":\"2.0\"}"),
            Err(FramingError::InterleavedFrame)
        ));
        assert!(!rx.is_in_progress());

        // Interleaved fragment with mismatched total_length.
        assert_eq!(rx.push_frame(&frames[0]).expect("f0"), None);
        let mut other = frames[1].clone();
        other[1..5].copy_from_slice(&((payload.len() + 1) as u32).to_be_bytes());
        assert!(matches!(
            rx.push_frame(&other),
            Err(FramingError::InterleavedFragment { .. })
        ));

        // Non-zero starting offset.
        assert!(matches!(
            rx.push_frame(&frames[1]),
            Err(FramingError::UnexpectedOffset {
                expected: 0,
                actual: MAX_FRAGMENT_CHUNK_BYTES,
            })
        ));

        // Gap in offset.
        assert_eq!(rx.push_frame(&frames[0]).expect("f0"), None);
        let mut gapped = frames[1].clone();
        gapped[5..9].copy_from_slice(&((MAX_FRAGMENT_CHUNK_BYTES + 1) as u32).to_be_bytes());
        assert!(matches!(
            rx.push_frame(&gapped),
            Err(FramingError::FragmentOutOfBounds { .. })
        ));

        // Zero-length chunk (9-byte header only).
        let mut empty_chunk = vec![FRAGMENT_MARKER];
        empty_chunk.extend_from_slice(&10u32.to_be_bytes());
        empty_chunk.extend_from_slice(&0u32.to_be_bytes());
        assert!(matches!(
            rx.push_frame(&empty_chunk),
            Err(FramingError::MalformedFragmentHeader { len: 9 })
        ));

        // total_length == 0.
        let mut zero_total = vec![FRAGMENT_MARKER];
        zero_total.extend_from_slice(&0u32.to_be_bytes());
        zero_total.extend_from_slice(&0u32.to_be_bytes());
        zero_total.push(b'a');
        assert!(matches!(
            rx.push_frame(&zero_total),
            Err(FramingError::InvalidTotalLength {
                total_length: 0,
                ..
            })
        ));

        // Single-frame starting with 0x00 must not be encoded as raw single frame.
        assert!(matches!(
            encode_frames(&[0x00, b'{', b'}'], MOBILE_MAX_MESSAGE_BYTES),
            Err(FramingError::InvalidSingleFramePrefix)
        ));
    }
}
