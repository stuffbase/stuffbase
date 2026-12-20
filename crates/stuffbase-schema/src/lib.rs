//! In-memory descriptions and typed Rust values. No default dependencies.
#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]
mod list;
mod model;
mod values;

pub use list::{List, Position};
pub use model::{Definition, Field, Kind, Schema, Shape};
pub use values::{Address, Blob, DateTime, Leaf, Link, Parent, Set, Text, Token, UInt};

/// One field type supplies its description and its borrowed value traversal.
pub trait Describe {
    const SHAPE: Shape;
    fn visit(&self, path: &str, emit: &mut impl FnMut(&str, Leaf<'_>));
    /// Rewrite links in place. Discard the temporary value on error: no rollback.
    fn resolve<E>(
        &mut self,
        _f: &mut impl FnMut(&'static str, &Address) -> Result<u128, E>,
    ) -> Result<(), E> {
        Ok(())
    }
}

pub trait Named: Describe {
    const NAME: &'static str;
    const KIND: Kind;
    const DEFINITION: Definition;
}

/// A transparent newtype with a distinct logical name and a built-in scalar base.
/// ```
/// use stuffbase_schema::*;
/// named_scalar!(pub Code: Token);
/// let code = Code(Token::new("A1").unwrap());
/// assert_eq!(Code::SHAPE, Shape::Named("Code", "Token"));
/// code.visit("code", &mut |_, leaf| assert_eq!(leaf, Leaf::Named("Code", &Leaf::Token("A1"))));
/// ```
#[macro_export]
macro_rules! named_scalar {
    ($vis:vis $name:ident : $base:ty $(,)?) => {
        $crate::__scalar_struct!($vis struct $name(pub $base););
        impl $crate::Describe for $name {
            const SHAPE: $crate::Shape = match <$base as $crate::Describe>::SHAPE {
                $crate::Shape::Atom(base) => $crate::Shape::Named(stringify!($name), base),
                _ => panic!("expected a built-in scalar"),
            };
            fn visit(&self, path: &str, emit: &mut impl FnMut(&str, $crate::Leaf<'_>)) {
                $crate::Describe::visit(&self.0, path, &mut |p, leaf| {
                    emit(p, $crate::Leaf::Named(stringify!($name), &leaf));
                });
            }
        }
    };
}

#[doc(hidden)]
#[cfg(feature = "serde")]
#[macro_export]
macro_rules! __scalar_struct {
    ($item:item) => {
        #[derive(Clone, Debug, Eq, PartialEq, ::serde::Serialize, ::serde::Deserialize)]
        #[serde(transparent)]
        $item
    };
}

#[doc(hidden)]
#[cfg(not(feature = "serde"))]
#[macro_export]
macro_rules! __scalar_struct {
    ($item:item) => {
        #[derive(Clone, Debug, Eq, PartialEq)]
        $item
    };
}

/// A name and field list are repeated mechanically; types implement the behavior.
/// Place `unique` declarations before the types. Use the declaring entity or
/// abstract type and mark each collection boundary with `[]`. Keys apply to
/// all rows of one relation, not just members belonging to the same owner.
/// ```
/// use stuffbase_schema::*;
/// fields! {
///     pub static MODEL;
///     unique("Base.entries[].namespace", "Base.entries[].key");
///     unique("Other.code");
///     Entry: Value { namespace: Token, key: Text }
///     Base: Abstract { entries: List<Entry> }
///     Other: Entity { base: Parent<Base>, code: Token }
/// }
/// MODEL.check().unwrap();
/// ```
///
/// ```
/// use stuffbase_schema::*;
/// fields! { pub static MODEL; Note: Entity { title: Text, next: Option<Link<Note>> } }
/// let note = Note { title: "hello".into(), next: None };
/// let mut paths = vec![];
/// note.visit("", &mut |path, _| paths.push(path.to_owned()));
/// assert_eq!(paths, ["title", "next"]);
/// assert_eq!(MODEL.get("Note").unwrap().fields.len(), 2);
/// ```
#[macro_export]
macro_rules! fields {
    (pub static $schema:ident; $($rest:tt)*) => {
        $crate::fields!(@parse $schema [] $($rest)*);
    };
    (@parse $schema:ident [$($keys:expr,)*] unique($($path:literal),+ $(,)?); $($rest:tt)*) => {
        $crate::fields!(@parse $schema [$($keys,)* &[$($path),+],] $($rest)*);
    };
    (@parse $schema:ident [$($keys:expr,)*] $( $(#[$attr:meta])* $name:ident : $kind:ident {
        $( $(#[$field_attr:meta])* $field:ident : $ty:ty ),* $(,)?
    } )+) => {
        $(
            $crate::__schema_struct! {
                $(#[$attr])*
                #[derive(Clone, Debug, PartialEq, Eq)]
                pub struct $name { $( $(#[$field_attr])* pub $field: $ty, )* }
            }

            impl $crate::Named for $name {
                const NAME: &'static str = stringify!($name);
                const KIND: $crate::Kind = $crate::Kind::$kind;
                const DEFINITION: $crate::Definition = $crate::Definition {
                    name: Self::NAME, kind: Self::KIND,
                    fields: &[$( $crate::Field { name: stringify!($field), shape: <$ty as $crate::Describe>::SHAPE }, )*],
                };
            }
            impl $crate::Describe for $name {
                const SHAPE: $crate::Shape = $crate::Shape::Object(stringify!($name));
                fn visit(&self, path: &str, emit: &mut impl FnMut(&str, $crate::Leaf<'_>)) {
                    $( $crate::Describe::visit(&self.$field, &$crate::child(path,stringify!($field)), emit); )*
                }
                fn resolve<E>(&mut self, f: &mut impl FnMut(&'static str, &$crate::Address) -> Result<u128, E>) -> Result<(), E> {
                    $( $crate::Describe::resolve(&mut self.$field, f)?; )*
                    Ok(())
                }
            }
        )+
        pub static $schema: $crate::Schema = $crate::Schema {
            unique: &[$($keys,)*],
            definitions: &[$( <$name as $crate::Named>::DEFINITION, )+],
        };
    };
}

// Select here, not with cfg(feature = "serde") in the downstream crate.
#[doc(hidden)]
#[cfg(feature = "serde")]
#[macro_export]
macro_rules! __schema_struct {
    ($item:item) => {
        #[derive(::serde::Serialize, ::serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        $item
    };
}

#[doc(hidden)]
#[cfg(not(feature = "serde"))]
#[macro_export]
macro_rules! __schema_struct {
    ($(#[$attr:meta])* pub struct $name:ident { $( $(#[$field_attr:meta])* pub $field:ident: $ty:ty, )* }) => {
        $(#[$attr])* pub struct $name { $( pub $field: $ty, )* }
    };
}

#[doc(hidden)]
pub fn child(path: &str, field: &str) -> String {
    if path.is_empty() {
        field.into()
    } else {
        format!("{path}.{field}")
    }
}
