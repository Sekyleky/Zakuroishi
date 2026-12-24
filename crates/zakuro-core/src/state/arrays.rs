//! arrays longer than serde takes, written as sequences, and bytes written
//! in one go.

use serde::de::Error;
use serde::ser::SerializeSeq;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// an array of any length, its items one after another.
pub fn serialize<S: Serializer, T: Serialize, const N: usize>(array: &[T; N], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(array.iter())
}

pub fn deserialize<'de, D: Deserializer<'de>, T: Deserialize<'de>, const N: usize>(deserializer: D) -> Result<[T; N], D::Error> {
    let items = Vec::<T>::deserialize(deserializer)?;
    let length = items.len();
    items.try_into().map_err(|_| D::Error::invalid_length(length, &"as many items as the array has"))
}

/// bytes all at once, rather than one at a time through serde. postcard
/// writes the same for both, so what reads a sequence of them reads these.
pub fn bytes<S: Serializer, T: AsRef<[u8]> + ?Sized>(bytes: &T, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_bytes(bytes.as_ref())
}

/// decoded samples, many at a time. postcard writes each as a varint of its
/// zigzag, which one at a time took most of the DSP's part of a state. it
/// writes a float as its bytes and counts nothing after a sequence's length,
/// so those bytes go eight at a time, for postcard alone.
pub fn samples<S: Serializer>(samples: &[i16], serializer: S) -> Result<S::Ok, S::Error> {
    let mut bytes = Vec::with_capacity(samples.len() * 3);
    for &sample in samples {
        let mut value = ((sample << 1) ^ (sample >> 15)) as u16;
        while value >= 0x80 {
            bytes.push(value as u8 | 0x80);
            value >>= 7;
        }
        bytes.push(value as u8);
    }
    let mut sequence = serializer.serialize_seq(Some(samples.len()))?;
    let (words, rest) = bytes.as_chunks();
    for &word in words {
        sequence.serialize_element(&f64::from_le_bytes(word))?;
    }
    for byte in rest {
        sequence.serialize_element(byte)?;
    }
    sequence.end()
}

/// arrays of arrays of arrays, the mixes of the DSP, their innermost items
/// one after another.
pub mod nested {
    use super::*;

    pub fn serialize<S: Serializer, T: Serialize, const A: usize, const B: usize, const C: usize>(
        array: &[[[T; C]; B]; A],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(array.iter().flatten().flatten())
    }

    pub fn deserialize<'de, D: Deserializer<'de>, T: Deserialize<'de> + Copy + Default, const A: usize, const B: usize, const C: usize>(
        deserializer: D,
    ) -> Result<[[[T; C]; B]; A], D::Error> {
        let items = Vec::<T>::deserialize(deserializer)?;
        if items.len() != A * B * C {
            return Err(D::Error::invalid_length(items.len(), &"as many items as the arrays have"));
        }
        let mut array = [[[T::default(); C]; B]; A];
        for (slot, item) in array.iter_mut().flatten().flatten().zip(items) {
            *slot = item;
        }
        Ok(array)
    }
}

#[cfg(test)]
mod tests {
    /// the shortcuts write what serde's own way does.
    #[test]
    fn samples_and_bytes_are_written_as_serde_writes_them() {
        #[derive(serde::Serialize)]
        struct Quick(#[serde(serialize_with = "super::samples")] Vec<i16>, #[serde(serialize_with = "super::bytes")] Vec<u8>);
        for length in [0, 1, 7, 8, 200, 65536] {
            let samples: Vec<i16> = (0..length).map(|i| (i as u16).wrapping_mul(40503) as i16).chain([i16::MIN, i16::MAX]).collect();
            let bytes: Vec<u8> = (0..length).map(|i| i as u8).collect();
            let plain = postcard::to_allocvec(&(&samples, &bytes)).unwrap();
            assert_eq!(postcard::to_allocvec(&Quick(samples, bytes)).unwrap(), plain, "{length}");
        }
    }
}
