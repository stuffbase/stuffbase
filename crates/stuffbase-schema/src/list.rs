use crate::{Address, Describe, Leaf, Shape};
use std::ops::Index;

#[cfg(feature = "serde")]
mod wire;

pub type Position = i64;

/// Sorted by unique position, not by value. Indexing uses zero-based rank;
/// use `get_at` for a position. A deferred view has no loaded entries and
/// must not be persisted as an empty list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct List<T>(Option<Vec<(Position, T)>>);

impl<T> Default for List<T> {
    fn default() -> Self {
        Self(Some(Vec::new()))
    }
}

impl<T> List<T> {
    pub fn from_positioned(
        iter: impl IntoIterator<Item = (Position, T)>,
    ) -> Result<Self, &'static str> {
        let mut entries: Vec<_> = iter.into_iter().collect();
        entries.sort_unstable_by_key(|e| e.0);
        if entries.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err("duplicate list position");
        }
        Ok(Self(Some(entries)))
    }

    pub fn deferred() -> Self {
        Self(None)
    }

    pub fn is_deferred(&self) -> bool {
        self.0.is_none()
    }

    fn entries(&self) -> &[(Position, T)] {
        self.0.as_deref().unwrap_or_default()
    }

    /// Number of loaded entries, not the size of an unloaded collection.
    pub fn len(&self) -> usize {
        self.entries().len()
    }

    /// Whether there are no loaded entries. Check `is_deferred` before writing.
    pub fn is_empty(&self) -> bool {
        self.entries().is_empty()
    }

    pub fn positioned(
        &self,
    ) -> impl DoubleEndedIterator<Item = (Position, &T)> + ExactSizeIterator {
        self.entries().iter().map(|(p, v)| (*p, v))
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> + ExactSizeIterator {
        self.into_iter()
    }

    pub fn get_at(&self, position: Position) -> Option<&T> {
        let entries = self.entries();
        entries
            .binary_search_by_key(&position, |e| e.0)
            .ok()
            .map(|i| &entries[i].1)
    }
}

impl<T> From<Vec<T>> for List<T> {
    fn from(values: Vec<T>) -> Self {
        Self(Some((0..=Position::MAX).zip(values).collect()))
    }
}

impl<T> Index<usize> for List<T> {
    type Output = T;
    fn index(&self, index: usize) -> &T {
        &self.entries()[index].1
    }
}

impl<'a, T> IntoIterator for &'a List<T> {
    type Item = &'a T;
    type IntoIter =
        std::iter::Map<std::slice::Iter<'a, (Position, T)>, fn(&'a (Position, T)) -> &'a T>;
    fn into_iter(self) -> Self::IntoIter {
        self.entries().iter().map(|e| &e.1)
    }
}

impl<T: Describe> Describe for List<T> {
    const SHAPE: Shape = Shape::List(&T::SHAPE);
    fn visit(&self, path: &str, emit: &mut impl FnMut(&str, Leaf<'_>)) {
        if !self.is_deferred() && self.is_empty() {
            emit(path, Leaf::EmptyList);
        }
        for (position, value) in self.positioned() {
            value.visit(&format!("{path}[{position}]"), emit);
        }
    }

    fn resolve<E>(
        &mut self,
        f: &mut impl FnMut(&'static str, &Address) -> Result<u128, E>,
    ) -> Result<(), E> {
        if let Some(entries) = &mut self.0 {
            for (_, value) in entries {
                value.resolve(f)?;
            }
        }
        Ok(())
    }
}
