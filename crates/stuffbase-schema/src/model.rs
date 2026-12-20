use crate::values::ATOMS;
use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Kind {
    Value,
    Abstract,
    Entity,
}

/// Wrappers compose: List<Option<Link<T>>> is not Option<List<Link<T>>>.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Shape {
    Atom(&'static str),
    /// Logical scalar name and its built-in representation, respectively.
    Named(&'static str, &'static str),
    Object(&'static str),
    Parent(&'static str),
    Link(&'static str),
    Option(&'static Shape),
    List(&'static Shape),
    Set(&'static Shape),
}

impl Shape {
    pub fn base_atom(&self) -> Option<&'static str> {
        match *self {
            Self::Atom(name) | Self::Named(_, name) => Some(name),
            _ => None,
        }
    }

    /// Strip wrappers, counting only the collection boundaries in a field path.
    fn element(self) -> Result<(Self, usize), String> {
        let mut ty = self;
        let mut depth = 0;
        let mut seen = HashSet::new();
        loop {
            let inner = match ty {
                Self::Option(Self::Option(_)) => return Err("nested Option is ambiguous".into()),
                Self::Option(inner) => inner,
                Self::List(inner) | Self::Set(inner) => {
                    depth += 1;
                    inner
                }
                _ => return Ok((ty, depth)),
            };
            if !seen.insert(std::ptr::from_ref(inner)) {
                return Err("recursive container shape".into());
            }
            ty = *inner;
        }
    }

    #[cfg(feature = "serde")]
    fn descriptor(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            Self::Atom(name) => json!({"kind":"atom", "name":name}),
            Self::Named(name, base) => json!({"kind":"named", "name":name, "base":base}),
            Self::Link(target) => json!({"kind":"link", "target":target}),
            Self::Parent(target) => json!({"kind":"parent", "target":target}),
            Self::Object(target) => json!({"kind":"object", "target":target}),
            Self::Option(inner) => json!({"kind":"option", "inner":inner.descriptor()}),
            Self::List(inner) => json!({"kind":"list", "inner":inner.descriptor()}),
            Self::Set(inner) => json!({"kind":"set", "inner":inner.descriptor()}),
        }
    }
}

impl fmt::Display for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Atom(n) | Self::Named(n, _) | Self::Object(n) => f.write_str(n),
            Self::Parent(n) => write!(f, "Parent<{n}>"),
            Self::Link(n) => write!(f, "Link<{n}>"),
            Self::Option(t) => write!(f, "Option<{t}>"),
            Self::List(t) => write!(f, "List<{t}>"),
            Self::Set(t) => write!(f, "Set<{t}>"),
        }
    }
}

#[derive(Debug)]
pub struct Field {
    pub name: &'static str,
    pub shape: Shape,
}
#[derive(Debug)]
pub struct Definition {
    pub name: &'static str,
    pub kind: Kind,
    pub fields: &'static [Field],
}

/// Already loaded by the compiler. No global registry or second model to parse.
#[derive(Debug)]
pub struct Schema {
    pub definitions: &'static [Definition],
    /// Each key lists the scalar paths that must be unique together.
    pub unique: &'static [&'static [&'static str]],
}

impl Schema {
    /// Describe a checked schema in declaration order. References stay symbolic.
    #[cfg(feature = "serde")]
    pub fn descriptor(&self) -> serde_json::Value {
        use serde_json::json;
        let definitions: Vec<_> = self
            .definitions
            .iter()
            .map(|d| {
                let kind = match d.kind {
                    Kind::Value => "value",
                    Kind::Entity => "entity",
                    Kind::Abstract => "abstract",
                };
                let fields: Vec<_> = d
                    .fields
                    .iter()
                    .map(|f| json!({"name": f.name, "shape": f.shape.descriptor()}))
                    .collect();
                json!({"name": d.name, "kind": kind, "fields": fields})
            })
            .collect();
        // Keep the identity of existing unconstrained databases unchanged.
        let mut descriptor = json!({"definitions": definitions});
        if !self.unique.is_empty() {
            descriptor["unique"] = json!(self.unique);
        }
        descriptor
    }

    pub fn get(&self, name: &str) -> Option<&'static Definition> {
        self.definitions.iter().find(|d| d.name == name)
    }

    /// Preorder. Visit each declared field, including containers, then expand
    /// inline values and parents. A link is always a leaf, even if self-referential.
    pub fn walk(&self, root: &str, mut emit: impl FnMut(&str, &Field)) -> Result<(), String> {
        self.walk_with_owner(root, |path, _, field| emit(path, field))
    }

    /// Also expose the definition declaring each field, even when reached via a parent or value.
    pub fn walk_with_owner(
        &self,
        root: &str,
        mut emit: impl FnMut(&str, &Definition, &Field),
    ) -> Result<(), String> {
        self.expand(root, "", &mut Vec::new(), &mut emit)
    }

    fn expand(
        &self,
        name: &str,
        path: &str,
        stack: &mut Vec<&'static str>,
        emit: &mut impl FnMut(&str, &Definition, &Field),
    ) -> Result<(), String> {
        let def = self
            .get(name)
            .ok_or_else(|| format!("unknown type: {name}"))?;
        if stack.contains(&def.name) {
            return Err(format!("{path}: recursive value; use Link"));
        }
        stack.push(def.name);
        let mut parent = false;
        for field in def.fields {
            let mut here = crate::child(path, field.name);
            emit(&here, def, field);
            let (ty, depth) = field.shape.element()?;
            here.push_str(&"[]".repeat(depth));
            match ty {
                Shape::Atom(_) | Shape::Named(..) => (),
                Shape::Option(_) | Shape::List(_) | Shape::Set(_) => unreachable!(),
                Shape::Link(target) => match self.get(target).map(|d| d.kind) {
                    Some(Kind::Entity | Kind::Abstract) => (),
                    Some(Kind::Value) => {
                        return Err(format!("{here}: invalid link target {target}"))
                    }
                    None => return Err(format!("{here}: missing link target {target}")),
                },
                Shape::Parent(target) | Shape::Object(target) => {
                    if matches!(ty, Shape::Parent(_)) {
                        if parent
                            || ty != field.shape
                            || def.kind == Kind::Value
                            || self.get(target).map(|d| d.kind) != Some(Kind::Abstract)
                        {
                            return Err(format!("{here}: invalid parent"));
                        }
                        parent = true;
                    } else if self.get(target).map(|d| d.kind) != Some(Kind::Value) {
                        return Err(format!("{here}: embed a Value or use Link/Parent"));
                    }
                    self.expand(target, &here, stack, emit)?;
                }
            }
        }
        stack.pop();
        Ok(())
    }

    pub fn check(&self) -> Result<(), String> {
        let mut types: HashSet<_> = ATOMS
            .iter()
            .chain(["Link", "Parent", "Set", "List", "Option"].iter())
            .map(|n| n.to_ascii_lowercase())
            .collect();
        let mut scalars = HashMap::new();
        for def in self.definitions {
            check_name(def.name)?;
            if !types.insert(def.name.to_ascii_lowercase()) {
                return Err(format!("duplicate or reserved type: {}", def.name));
            }
            let mut fields = HashSet::new();
            for field in def.fields {
                check_name(field.name)?;
                if !fields.insert(field.name.to_ascii_lowercase()) {
                    return Err(format!("duplicate field: {}.{}", def.name, field.name));
                }
                let (ty, _) = field.shape.element()?;
                if let Some(atom) = ty.base_atom() {
                    if !ATOMS.contains(&atom) {
                        return Err(format!("unknown atom: {atom}"));
                    }
                }
                if let Shape::Named(name, base) = ty {
                    check_name(name)?;
                    match scalars.insert(name, base) {
                        None if !types.insert(name.to_ascii_lowercase()) => {
                            return Err(format!("duplicate or reserved scalar: {name}"))
                        }
                        Some(old) if old != base => {
                            return Err(format!("conflicting bases for {name}"))
                        }
                        _ => (),
                    }
                }
            }
        }
        for def in self.definitions {
            self.walk(def.name, |_, _| {})?;
        }
        for &key in self.unique {
            if key.is_empty() {
                return Err("empty unique key".into());
            }
            let mut relation = None;
            let mut seen = HashSet::new();
            for &path in key {
                if !seen.insert(path) {
                    return Err(format!("duplicate unique field: {path}"));
                }
                let current = self.unique_relation(path)?;
                if relation.replace(current).is_some_and(|r| r != current) {
                    return Err(format!("unique key spans different relations: {key:?}"));
                }
            }
        }
        Ok(())
    }

    // An embedded value shares its enclosing row. A parent has a separate
    // declaration and must be addressed directly, never through a subtype.
    fn unique_relation<'a>(&self, path: &'a str) -> Result<&'a str, String> {
        let invalid = || format!("invalid unique field: {path}");
        let (root, fields) = path.split_once('.').ok_or_else(invalid)?;
        let mut def = self
            .get(root)
            .filter(|d| d.kind != Kind::Value)
            .ok_or_else(invalid)?;
        let mut parts = fields.split('.').peekable();
        while let Some(part) = parts.next() {
            let name = part.trim_end_matches("[]");
            let field = def
                .fields
                .iter()
                .find(|f| f.name == name)
                .ok_or_else(invalid)?;
            let (shape, depth) = field.shape.element()?;
            if part.len() - name.len() != depth * 2 {
                return Err(invalid());
            }
            match shape {
                Shape::Object(target) => def = self.get(target).ok_or_else(invalid)?,
                Shape::Atom(_) | Shape::Named(..) | Shape::Link(_) if parts.peek().is_none() => {
                    return Ok(path
                        .rsplit_once("[]")
                        .map_or(root, |(relation, _)| relation));
                }
                _ => return Err(invalid()),
            }
        }
        Err(invalid())
    }
}

fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "_"
        || name.as_bytes()[0].is_ascii_digit()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(format!("invalid schema name: {name:?}"));
    }
    Ok(())
}
