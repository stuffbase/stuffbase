use super::{List, Position};
use serde::de::{value::MapAccessDeserializer, Error, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{fmt, marker::PhantomData};

#[derive(Serialize)]
struct Entry<T> {
    #[serde(serialize_with = "serialize_position")]
    position: Position,
    value: T,
}

fn serialize_position<S: Serializer>(p: &Position, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(p)
}

impl<T: Serialize> Serialize for List<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if self.is_deferred() {
            return s.collect_map([("deferred", true)]);
        }
        if self.positioned().map(|e| e.0).eq((0..).take(self.len())) {
            return s.collect_seq(self);
        }
        s.collect_map([("positioned", Positioned(self))])
    }
}

struct Positioned<'a, T>(&'a List<T>);
impl<T: Serialize> Serialize for Positioned<'_, T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(
            self.0
                .positioned()
                .map(|(position, value)| Entry { position, value }),
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sparse<T> {
    positioned: Vec<Entry<T>>,
}

// Use the original scalar type; some formats coerce numbers to strings.
struct PositionString(Position);
impl<'de> Deserialize<'de> for PositionString {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Decimal;
        impl Visitor<'_> for Decimal {
            type Value = PositionString;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a canonical i64 position string")
            }
            fn visit_str<E: Error>(self, s: &str) -> Result<Self::Value, E> {
                let p = s.parse::<Position>().map_err(E::custom)?;
                if s != p.to_string() {
                    return Err(E::custom("expected a canonical i64 position string"));
                }
                Ok(PositionString(p))
            }
        }
        d.deserialize_any(Decimal)
    }
}

// Require an object and an explicit value even when T is Option<_>.
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Entry<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = Entry<T>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a positioned list entry")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                #[derive(Deserialize)]
                #[serde(field_identifier, rename_all = "lowercase")]
                enum Field {
                    Position,
                    Value,
                }
                let (mut position, mut value) = (None, None);
                while let Some(field) = map.next_key()? {
                    match field {
                        Field::Position if position.is_none() => {
                            position = Some(map.next_value::<PositionString>()?.0)
                        }
                        Field::Value if value.is_none() => value = Some(map.next_value()?),
                        Field::Position => return Err(A::Error::duplicate_field("position")),
                        Field::Value => return Err(A::Error::duplicate_field("value")),
                    }
                }
                Ok(Entry {
                    position: position.ok_or_else(|| A::Error::missing_field("position"))?,
                    value: value.ok_or_else(|| A::Error::missing_field("value"))?,
                })
            }
        }
        d.deserialize_map(ObjectVisitor(PhantomData))
    }
}

struct ListVisitor<T>(PhantomData<T>);
impl<'de, T: Deserialize<'de>> Visitor<'de> for ListVisitor<T> {
    type Value = List<T>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array or an object with positioned entries")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<List<T>, A::Error> {
        let mut entries = Vec::new();
        while let Some(value) = seq.next_element()? {
            entries.push((entries.len() as Position, value));
        }
        Ok(List(Some(entries)))
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<List<T>, A::Error> {
        let sparse = Sparse::<T>::deserialize(MapAccessDeserializer::new(map))?;
        List::from_positioned(sparse.positioned.into_iter().map(|e| (e.position, e.value)))
            .map_err(A::Error::custom)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for List<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(ListVisitor(PhantomData))
    }
}
