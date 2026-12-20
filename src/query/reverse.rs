//! Backlinks are virtual, typed collections of distinct referring objects.
//! No second declaration, persisted edge table, or database upgrade is needed.
use super::*;

pub(super) fn is_a(schema: &Schema, mut class: &Definition, target: &str) -> bool {
    // `Schema::check` rejects cycles. Stop at the first declared root.
    loop {
        if class.name == target {
            return true;
        }
        let Some(parent) = class.fields.iter().find_map(|f| match f.shape {
            Shape::Parent(name) => schema.get(name),
            _ => None,
        }) else {
            return false;
        };
        class = parent;
    }
}

pub(super) fn append(adapter: &dyn Adapter, target: &Definition, out: &mut Vec<Field>) {
    let schema = adapter.schema();
    let classes = || schema.definitions.iter().filter(|d| d.kind != Kind::Value);
    for declared in classes() {
        // Visit only *declared* fields, not inherited ones or other backlinks.
        // This also picks up references embedded in nested value collections.
        let mut direct = Vec::new();
        adapter.query_fields(schema, declared, &mut direct);
        for link in direct
            .into_iter()
            .filter(|f| f.target.is_some_and(|t| is_a(schema, target, t)))
        {
            for source in classes().filter(|s| is_a(schema, s, declared.name)) {
                let key = format!("<{}[{}]", link.key, source.name);
                let (relation, batch_relation) = relation(adapter, &link, declared, source);
                let start = out.len();
                add_field(
                    out,
                    key.clone(),
                    Shape::Link(source.name),
                    &relation,
                    "value",
                    Some(&key),
                    false,
                );
                add_field(
                    out,
                    format!("{key}.count"),
                    Shape::Atom("UInt"),
                    &relation,
                    "",
                    None,
                    false,
                );
                for f in &mut out[start..] {
                    f.reverse = Some(Reverse {
                        field: link.key.clone(),
                        declared: declared.name,
                        source: source.name,
                        batch_relation: batch_relation.clone(),
                    });
                }
            }
        }
    }
}

// Keep the same (owner_id, value) convention as a forward collection. The
// declared field selects the physical column; a subtype constraint narrows
// the source via its membership table, never a client-provided SQL fragment.
fn relation(
    adapter: &dyn Adapter,
    link: &Field,
    declared: &Definition,
    source: &Definition,
) -> (String, String) {
    let owner = link.owner();
    let join = if source.name == declared.name {
        String::new()
    } else {
        format!(
            " JOIN {} sub ON sub.id=edge.{owner}",
            adapter.table(source.name)
        )
    };
    // Even for a single link, prevent flattening the reverse scan into a
    // correlated subquery that walks every referring row for each target.
    let column = &link.column;
    let distinct = if link.many { "DISTINCT " } else { "" };
    let sql = format!(
        "SELECT {distinct}edge.{column} AS owner_id, edge.{owner} AS value
         FROM {} edge{join} WHERE edge.{column} IS NOT NULL",
        link.table
    );
    // A batched projection visits the forward table only once. Allow SQLite
    // to push its selected parent IDs down instead of materializing all edges.
    (
        format!("(WITH sb_edges AS MATERIALIZED ({sql}) SELECT owner_id,value FROM sb_edges)"),
        format!("({sql})"),
    )
}
