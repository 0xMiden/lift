//! How a role's own files hold protocol values: as hex of their canonical bytes, inside JSON.

use miden_protocol::utils::serde::{Deserializable, Serializable};
use serde::{Deserialize, Deserializer, Serializer, de::Error};

pub(super) fn to_hex(value: &impl Serializable) -> String {
    let bytes = value.to_bytes();
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

pub(super) fn from_hex<T: Deserializable>(text: &str) -> anyhow::Result<T> {
    anyhow::ensure!(text.len().is_multiple_of(2), "odd number of hex digits");
    let bytes = (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2).unwrap_or("zz"), 16))
        .collect::<Result<Vec<u8>, _>>()?;
    Ok(T::read_from_bytes(&bytes)?)
}

/// `#[serde(with = "wire")]` for one value.
pub(super) mod wire {
    use super::*;

    pub fn serialize<T: Serializable, S: Serializer>(value: &T, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(&to_hex(value))
    }

    pub fn deserialize<'de, T: Deserializable, D: Deserializer<'de>>(
        from: D,
    ) -> Result<T, D::Error> {
        from_hex(&String::deserialize(from)?).map_err(D::Error::custom)
    }
}

/// `#[serde(with = "wire_opt")]` for an optional value.
pub(super) mod wire_opt {
    use super::*;

    pub fn serialize<T: Serializable, S: Serializer>(
        value: &Option<T>,
        to: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => to.serialize_some(&to_hex(value)),
            None => to.serialize_none(),
        }
    }

    pub fn deserialize<'de, T: Deserializable, D: Deserializer<'de>>(
        from: D,
    ) -> Result<Option<T>, D::Error> {
        Option::<String>::deserialize(from)?
            .map(|text| from_hex(&text).map_err(D::Error::custom))
            .transpose()
    }
}
