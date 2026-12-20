//! Search equality operands, not records. Count each matching owner once per
//! value, including when its list contains the same reference several times.
use super::{paths, predicate, Adapter, Choices, Field, Filter, Query, Sql, MAX_VALUE};
use anyhow::{ensure, Context, Result};
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Value};

#[allow(clippy::too_many_arguments)]
pub(super) fn page(
    adapter: &dyn Adapter,
    db: &Connection,
    f: &Field,
    from: &str,
    args: &[Sql],
    request: &Choices,
    fields: &[Field],
    query: &Query,
) -> Result<Value> {
    let (limit, offset) = (query.limit, query.offset);
    let search = &request.search;
    ensure!(search.len() <= MAX_VALUE, "filter argument too long");
    let projection = paths::projection(&[f]);
    let column = &projection.values[0];
    let mut extra = Vec::new();
    let mut predicate = format!("{column} IS NOT NULL");
    let scopes = f.scopes();
    for term in &request.within {
        // A sibling block is evaluated at its parent, not joined to the
        // candidate's child. Reuse the ordinary member predicate compiler.
        let path = match term {
            Filter::Leaf(leaf) => leaf.field.clone(),
            Filter::Member(block) => format!("{}.count", block.field),
        };
        let other = fields
            .iter()
            .find(|x| x.key == path)
            .context("invalid field for class")?;
        let prefix = other.scopes();
        ensure!(
            !prefix.is_empty() && scopes.starts_with(&prefix),
            "invalid choice request"
        );
        let bindings = prefix
            .into_iter()
            .map(|key| (key.to_owned(), projection.bindings[key].clone()))
            .collect();
        predicate += " AND ";
        predicate += &predicate::conjunction(
            std::slice::from_ref(term),
            fields,
            &adapter.table(&query.class),
            &bindings,
            &mut extra,
        )?;
    }
    let select = if f.kind == "Link" {
        // Resolve names only for references of filtered owners. A #ID lookup
        // is exact, even for IDs larger than a JavaScript safe integer.
        let (names, joins) = adapter.label_sql();
        let name = format!("coalesce({names}, e.kind)");
        let mut by_name = String::new();
        if let Some(id) = search
            .strip_prefix('#')
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            let Ok(id) = id.parse::<i64>() else {
                return Ok(json!({"choices":[],"more":false}));
            };
            predicate += &format!(" AND {column} = ?");
            extra.push(Sql::Integer(id));
        } else if !search.is_empty() {
            by_name = format!(" WHERE instr({name}, ?) > 0");
            extra.push(Sql::Text(search.clone()));
        }
        // Search the entire stored name, but bound the display text. Never
        // truncate the distinguishing ID or convert it to a JSON number.
        format!("SELECT CAST(v AS TEXT),
            (CASE WHEN length({name}) > {MAX_VALUE} THEN substr({name},1,{MAX_VALUE}) || '…' ELSE {name} END) || ' #' || v, n
            FROM candidates JOIN entities e ON e.id=v{joins}{by_name}")
    } else {
        // The byte limit must match Field::bind; truncation would change eq.
        predicate += &format!(" AND length(CAST({column} AS BLOB)) BETWEEN 1 AND {MAX_VALUE}");
        if !search.is_empty() {
            predicate += &format!(" AND instr({column}, ?) > 0");
            extra.push(Sql::Text(search.clone()));
        }
        "SELECT v,v,n FROM candidates".into()
    };
    let sql = format!(
        "WITH candidates AS (
        SELECT {column} AS v, count(DISTINCT c.id) AS n
        FROM (SELECT c.id {from}) c {}
        WHERE {predicate} GROUP BY {column}
    ) {select} ORDER BY v LIMIT ? OFFSET ?",
        projection.joins
    );
    extra.extend([
        Sql::Integer((limit + 1) as i64),
        Sql::Integer(offset as i64),
    ]);
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(args.iter().chain(&extra)))?;
    let mut choices = Vec::new();
    while let Some(row) = rows.next()? {
        if choices.len() == limit {
            return Ok(json!({"choices":choices,"more":true}));
        }
        choices.push(json!({"value":row.get::<_, String>(0)?,"label":row.get::<_, String>(1)?,"count":row.get::<_, i64>(2)?}));
    }
    Ok(json!({"choices":choices,"more":false}))
}
