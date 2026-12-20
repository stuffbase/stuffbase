use super::{Address, Link, PhantomData, Set, Token};
use serde::{de::Error, Deserialize, Deserializer, Serialize, Serializer};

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
