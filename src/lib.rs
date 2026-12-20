//! Schema-driven SQLite storage and read-only exploration, independent of any application.
#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]
pub mod api;
mod calendar;
mod database;
pub mod query;
mod saved;
pub mod storage;
mod validate;
pub use calendar::date_time;
pub use database::{Database, Writer};
pub use query::{Query, Select};
pub use saved::SavedQueries;
pub use stuffbase_schema as schema;

/// Common declarations used when defining an application schema.
pub mod prelude {
    pub use crate::schema::{
        fields, named_scalar, Blob, DateTime, Link, List, Parent, Set, Text, Token, UInt,
    };
    pub use crate::{Database, Select};
}
