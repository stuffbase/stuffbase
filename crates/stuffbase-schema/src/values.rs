use crate::{Describe, Kind, Named, Shape};
use std::marker::PhantomData;

#[cfg(feature = "serde")]
mod wire;

pub type Text = String;
pub type UInt = u64;

/// Arbitrary bytes, including the empty sequence. The wire format is lowercase hex.
/// ```
/// use stuffbase_schema::{Blob, Describe, Leaf};
/// let blob = Blob(vec![0, 255]);
/// blob.visit("payload", &mut |_, leaf| assert_eq!(leaf, Leaf::Bytes(&[0, 255])));
/// ```
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Blob(pub Vec<u8>);

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "String")
)]
pub struct Token(String);
impl Token {
    pub fn new(s: impl Into<String>) -> Result<Self, &'static str> {
        let s = s.into();
        if s.is_empty() || s.trim() != s {
            return Err("expected nonempty trimmed text");
        }
        Ok(Self(s))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

// Calendar validation belongs to consumers.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(transparent)
)]
pub struct DateTime(pub String);

/// The callback borrows payloads. Missing and empty values emit explicit events.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Leaf<'a> {
    Missing,
    EmptyList,
    EmptySet,
    Bool(bool),
    UInt(UInt),
    Text(&'a str),
    Token(&'a str),
    DateTime(&'a str),
    /// A logical scalar name and its borrowed representation.
    Named(&'static str, &'a Leaf<'a>),
    /// Borrowed bytes of a Blob or custom scalar.
    Bytes(&'a [u8]),
    Link(&'static str, u128),
    LocalLink(&'static str, &'a str),
}

macro_rules! atoms {
    ($($ty:ty, $name:ident, $v:ident => $expr:expr;)*) => {
        pub(crate) const ATOMS: &[&str] = &[$(stringify!($name)),*];
        $(impl Describe for $ty {
            const SHAPE: Shape = Shape::Atom(stringify!($name));
            fn visit(&self, path: &str, emit: &mut impl FnMut(&str, Leaf<'_>)) {
                let $v = self;
                emit(path, $expr);
            }
        })*
    };
}
atoms! {
    bool, Bool, v => Leaf::Bool(*v);
    UInt, UInt, v => Leaf::UInt(*v);
    Text, Text, v => Leaf::Text(v);
    Token, Token, v => Leaf::Token(v.as_str());
    DateTime, DateTime, v => Leaf::DateTime(&v.0);
    Blob, Blob, v => Leaf::Bytes(&v.0);
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Address {
    Local(Token),
    Stored(u128),
}

/// An address, never the target object. There is no implicit loading.
/// ```compile_fail
/// use stuffbase_schema::*;
/// fields! { pub static MODEL; Label: Value { key: Token } Note: Entity { tag: Link<Label> } }
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Link<T>(Address, PhantomData<fn() -> T>);
impl<T: Named> Link<T> {
    pub fn new(id: u128) -> Self {
        Self(Address::Stored(id), PhantomData)
    }
    pub fn local(key: Token) -> Self {
        Self(Address::Local(key), PhantomData)
    }
    pub fn address(&self) -> &Address {
        &self.0
    }
    pub fn id(&self) -> Option<u128> {
        match self.0 {
            Address::Stored(id) => Some(id),
            Address::Local(_) => None,
        }
    }
}
impl<T: Named> Describe for Link<T> {
    const SHAPE: Shape = {
        assert!(
            !matches!(T::KIND, Kind::Value),
            "a value is not a link target"
        );
        Shape::Link(T::NAME)
    };
    fn visit(&self, path: &str, emit: &mut impl FnMut(&str, Leaf<'_>)) {
        emit(
            path,
            match &self.0 {
                Address::Stored(id) => Leaf::Link(T::NAME, *id),
                Address::Local(key) => Leaf::LocalLink(T::NAME, key.as_str()),
            },
        )
    }
    fn resolve<E>(
        &mut self,
        f: &mut impl FnMut(&'static str, &Address) -> Result<u128, E>,
    ) -> Result<(), E> {
        self.0 = Address::Stored(f(T::NAME, &self.0)?);
        Ok(())
    }
}

/// ```compile_fail
/// use stuffbase_schema::*;
/// fields! { pub static MODEL; Note: Entity { title: Text } Bad: Entity { parent: Parent<Note> } }
/// ```
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(transparent)
)]
pub struct Parent<T>(pub T);
impl<T> std::ops::Deref for Parent<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
impl<T: Named> Describe for Parent<T> {
    const SHAPE: Shape = {
        assert!(
            matches!(T::KIND, Kind::Abstract),
            "only abstract types can be parents"
        );
        Shape::Parent(T::NAME)
    };
    fn visit(&self, path: &str, emit: &mut impl FnMut(&str, Leaf<'_>)) {
        self.0.visit(path, emit)
    }
    fn resolve<E>(
        &mut self,
        f: &mut impl FnMut(&'static str, &Address) -> Result<u128, E>,
    ) -> Result<(), E> {
        self.0.resolve(f)
    }
}

impl<T: Describe> Describe for Option<T> {
    const SHAPE: Shape = Shape::Option(&T::SHAPE);
    fn visit(&self, path: &str, emit: &mut impl FnMut(&str, Leaf<'_>)) {
        match self {
            Some(value) => value.visit(path, emit),
            None => emit(path, Leaf::Missing),
        }
    }
    fn resolve<E>(
        &mut self,
        f: &mut impl FnMut(&'static str, &Address) -> Result<u128, E>,
    ) -> Result<(), E> {
        if let Some(value) = self {
            value.resolve(f)?;
        }
        Ok(())
    }
}
impl<T: Describe> Describe for Vec<T> {
    const SHAPE: Shape = Shape::List(&T::SHAPE);
    fn visit(&self, path: &str, emit: &mut impl FnMut(&str, Leaf<'_>)) {
        if self.is_empty() {
            emit(path, Leaf::EmptyList);
        }
        for (i, value) in self.iter().enumerate() {
            value.visit(&format!("{path}[{i}]"), emit);
        }
    }
    fn resolve<E>(
        &mut self,
        f: &mut impl FnMut(&'static str, &Address) -> Result<u128, E>,
    ) -> Result<(), E> {
        self.iter_mut().try_for_each(|value| value.resolve(f))
    }
}

/// Small, unordered, Eq-only collection. Traversal order is not identity.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize), serde(transparent))]
pub struct Set<T>(Vec<T>);
impl<T> Default for Set<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}
impl<T: Eq> Set<T> {
    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.0.iter()
    }
}
impl<T: Eq> FromIterator<T> for Set<T> {
    fn from_iter<I: IntoIterator<Item = T>>(items: I) -> Self {
        let mut values = Vec::new();
        for x in items {
            if !values.contains(&x) {
                values.push(x);
            }
        }
        Self(values)
    }
}
impl<T: Eq, const N: usize> From<[T; N]> for Set<T> {
    fn from(items: [T; N]) -> Self {
        items.into_iter().collect()
    }
}
impl<T: Eq> PartialEq for Set<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0.len() == other.0.len() && self.iter().all(|x| other.0.contains(x))
    }
}
impl<T: Eq> Eq for Set<T> {}
impl<T: Describe + Eq> Describe for Set<T> {
    const SHAPE: Shape = Shape::Set(&T::SHAPE);
    fn visit(&self, path: &str, emit: &mut impl FnMut(&str, Leaf<'_>)) {
        if self.0.is_empty() {
            emit(path, Leaf::EmptySet);
        }
        for (i, value) in self.iter().enumerate() {
            value.visit(&format!("{path}[{i}]"), emit);
        }
    }
    fn resolve<E>(
        &mut self,
        f: &mut impl FnMut(&'static str, &Address) -> Result<u128, E>,
    ) -> Result<(), E> {
        let mut values = std::mem::take(&mut self.0);
        values.resolve(f)?;
        *self = values.into_iter().collect();
        Ok(())
    }
}
