//! Stable snippet identities and the shared FNV-1a hash helper.
//!
//! An identity is exactly 32 lowercase hexadecimal digits, safe to embed in a
//! `feature.snippet:<local-id>` generic record. The identity is assigned once
//! when the library creates the snippet and never changes when the name, body,
//! tags or keyword are edited.

use std::fmt;

use crate::error::SnippetError;

const HEX_LEN: usize = 32;

// FNV-1a 128-bit parameters (public-domain algorithm).
const FNV_OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

/// A stable, opaque snippet identity (`<32 lowercase hex digits>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SnippetId(String);

impl SnippetId {
    /// Parses a 32-digit lowercase hexadecimal identity.
    pub fn parse(raw: &str) -> Result<Self, SnippetError> {
        if raw.len() != HEX_LEN {
            return Err(SnippetError::InvalidId {
                reason: format!(
                    "expected {HEX_LEN} lowercase hex digits, found {}",
                    raw.len()
                ),
            });
        }
        for (position, byte) in raw.bytes().enumerate() {
            if !byte.is_ascii_digit() && !(b'a'..=b'f').contains(&byte) {
                return Err(SnippetError::InvalidId {
                    reason: format!(
                        "non-lowercase-hex character {:?} at byte {position}",
                        char::from(byte)
                    ),
                });
            }
        }
        Ok(Self(raw.to_owned()))
    }

    /// Derives an identity from library-controlled seed material.
    ///
    /// The seed must be unique per snippet (the library mixes a counter and
    /// timestamps into it). The caller still checks for collisions.
    pub(crate) fn generate(seed: &str) -> Self {
        Self(fnv1a_128_hex(seed.as_bytes()))
    }

    /// The canonical 32 lowercase hexadecimal digits.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SnippetId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::str::FromStr for SnippetId {
    type Err = SnippetError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse(raw)
    }
}

/// Lowercase hexadecimal FNV-1a 128-bit hash of arbitrary bytes.
pub(crate) fn fnv1a_128_hex(bytes: &[u8]) -> String {
    let mut hash = FNV_OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    let mut hex = String::with_capacity(HEX_LEN);
    for shift in (0..HEX_LEN).rev() {
        let nibble = ((hash >> (shift * 4)) & 0x0f) as u8;
        hex.push(char::from(if nibble < 10 {
            b'0' + nibble
        } else {
            b'a' + (nibble - 10)
        }));
    }
    hex
}
