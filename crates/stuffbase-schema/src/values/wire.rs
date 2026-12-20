use super::{Address, Blob, Link, PhantomData, Set, Token};
use serde::{de::Error, Deserialize, Deserializer, Serialize, Serializer};

impl Serialize for Blob {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut text = String::with_capacity(self.0.len() * 2);
        for &byte in &self.0 {
            text.push(HEX[(byte >> 4) as usize] as char);
            text.push(HEX[(byte & 15) as usize] as char);
        }
        s.serialize_str(&text)
    }
}

struct BlobVisitor;
impl serde::de::Visitor<'_> for BlobVisitor {
    type Value = Blob;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an even-length lowercase hex string")
    }
    fn visit_str<E: Error>(self, text: &str) -> Result<Blob, E> {
        fn digit<E: Error>(b: u8) -> Result<u8, E> {
            match b {
                b'0'..=b'9' => Ok(b - b'0'),
                b'a'..=b'f' => Ok(b - b'a' + 10),
                _ => Err(E::custom("expected lowercase hex")),
            }
        }
        let (pairs, tail) = text.as_bytes().as_chunks::<2>();
        if !tail.is_empty() {
            return Err(E::custom("odd-length hex string"));
        }
        let mut bytes = Vec::with_capacity(pairs.len());
        for &[hi, lo] in pairs {
            bytes.push(digit::<E>(hi)? << 4 | digit::<E>(lo)?);
        }
        Ok(Blob(bytes))
    }
}

impl<'de> Deserialize<'de> for Blob {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        if d.is_human_readable() {
            d.deserialize_any(BlobVisitor)
        } else {
            d.deserialize_str(BlobVisitor)
        }
    }
}

impl TryFrom<String> for Token {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl<'de, T: Deserialize<'de> + Eq> Deserialize<'de> for Set<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Vec::<T>::deserialize(d)?.into_iter().collect())
    }
}

const IDS: std::ops::RangeInclusive<u128> = 1..=i64::MAX as u128;
const INVALID_LINK: &str = "expected @key or a canonical positive signed-64-bit decimal ID string";

impl<T> Serialize for Link<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match &self.0 {
            Address::Local(key) => s.collect_str(&format_args!("@{}", key.as_str())),
            Address::Stored(id) if IDS.contains(id) => s.collect_str(id),
            Address::Stored(_) => Err(serde::ser::Error::custom(INVALID_LINK)),
        }
    }
}

struct LinkVisitor;
impl serde::de::Visitor<'_> for LinkVisitor {
    type Value = Address;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(INVALID_LINK)
    }
    fn visit_str<E: Error>(self, text: &str) -> Result<Address, E> {
        if let Some(key) = text.strip_prefix('@') {
            return Token::new(key).map(Address::Local).map_err(E::custom);
        }
        let id = text.parse::<u128>().map_err(|_| E::custom(INVALID_LINK))?;
        if !IDS.contains(&id) || text != id.to_string() {
            return Err(E::custom(INVALID_LINK));
        }
        Ok(Address::Stored(id))
    }
}

impl<'de, T> Deserialize<'de> for Link<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // Request the original scalar type: YAML can coerce numbers to String.
        Ok(Self(d.deserialize_any(LinkVisitor)?, PhantomData))
    }
}
