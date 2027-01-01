# Stuffbase

**A database for stuff.** · [中文](README.zh-CN.md) · [Web explorer](https://github.com/stuffbase/stuffbase-web)

Define your objects once in Rust. Stuffbase uses that schema to store them in SQLite, validate links, compile queries, and tell a browser what it can display and filter. There's no schema file to keep in sync with your structs.

```rust
use stuffbase::prelude::*;

fields! {
    pub static THINGS;
    Thing: Entity { name: Text, price: UInt }
}

let mut db = Database::memory(&THINGS)?;
let id = db.insert(&Thing { name: "Pencil".into(), price: 2 })?;
let pencil: Thing = db.read(id)?;
assert_eq!(pencil.price, 2);
# Ok::<(), anyhow::Error>(())
```

## Try it

Use stable Rust and a C compiler for bundled SQLite. No database server is needed.

```sh
git clone https://github.com/stuffbase/stuffbase.git
cd stuffbase
cargo run --locked --example hello
```

The [small example](examples/hello.rs) inserts three items and prints the ones costing at most 10, highest price first:

```text
Notebook: 8
Pencil: 2
```

## Explore a workshop in your browser

From the same checkout:

```sh
git clone https://github.com/stuffbase/stuffbase-web.git ../stuffbase-web
cargo run --locked --features http --example workshop
```

Open the printed loopback URL. No Node.js, frontend build, account, or external storage required. The [workshop](examples/workshop/README.md) uses an in-memory database and synthetic data. Stop with Ctrl+C. Without the sibling checkout, the example serves just the read API.

The interesting part is [the entire schema](examples/workshop/schema.rs). `Tool` and `Cabinet` inherit `Asset`. An asset's location and an inspection station share the **same** `Location` value type. A loan can refer to either kind of asset. The explorer reads the schema over HTTP; it contains no workshop-specific code.

## Collections and records

Use `group: {by, select, sort}` to project and sort collection keys separately from their members. A Link key is one object, even on a reverse path. Keep the root `select` and `sort` for the records revealed by drilling or expanding. See [collection queries and replay](docs/collections.md).

To find workshop assets whose serial ends in `-01` or `-02`, send this to `POST /api/query`:

```json
{"class":"Asset","filters":[{"field":"Asset.serial","op":"suffixAny","value":"-01,-02"}]}
```

`suffixAny` is available on `Text` and `Token`, including named scalars based on them. Supply one `value` string with 1–16 distinct, nonempty suffixes separated by ASCII commas, and no `end`. Each suffix is at most 128 UTF-8 bytes, with no leading or trailing whitespace or control characters anywhere. Matching is case-sensitive and literal: `.`, `%`, `_` and Unicode characters match exactly, without normalization or type conversion. Missing values never match. The same filter works inside `member` and relation selections, before counting, grouping and paging. Existing request limits apply.

## Follow a link either way

`Asset.owner` points to a `Technician`. Starting at a technician, request their name, count just their tools (not cabinets), and expand a page of tools. No reverse field is stored or declared on `Technician`.

```json
{
  "class": "Technician",
  "select": {
    "name": "Technician.name",
    "toolCount": "<Asset.owner[Tool].count",
    "tools": {
      "field": "<Asset.owner[Tool]",
      "sort": [{"field": "Asset.serial", "dir": "desc"}],
      "limit": 1,
      "select": {"serial": "Asset.serial", "room": "Asset.location.room"}
    }
  }
}
```

Send this to `POST /api/query` or deserialize it as a Rust `Query`. Every technician gets their **own** page. For a single ID, use the same selection with `get_selected` or `POST /api/get`. See [paths, projections, limits and worked examples](docs/relations.md). This is a structured query protocol, not a GraphQL or EdgeQL endpoint. No storage change is required.

## Use the library

```toml
[dependencies]
stuffbase = { git = "https://github.com/stuffbase/stuffbase.git" }
serde = { version = "1", features = ["derive"] }
```

- **Objects:** `Value` for embedded data, `Abstract` for shared fields, `Entity` for independently stored objects. Compose `Option`, `List`, `Set`, `Parent` and `Link`. Use `named_scalar!` for meaningful names over existing scalars.
- **Storage:** `Database::create(path, &SCHEMA)` creates a new file without overwriting one. Use `open` or `open_readonly` to reopen it. `insert`, `replace` and `transaction` check data and commit atomically. A link targets an existing object of a compatible type, not a duplicate of its data.
- **Queries:** follow declared links, bind conditions to the same collection member, request value counts, sort by multiple fields, and group by discrete values or continuous ranges. Each group carries the predicates needed to drill into it. See the [integration tests](tests/independent.rs).
- **Browser contract:** `Database::request` handles `GET /api/model`, `POST /api/get` and `POST /api/query`. You own the HTTP transport and access policy. The [example server](examples/workshop.rs) is local-only and does not implement authentication.

**Early-stage software.** The schema is compiled into the application. A mismatched database is rejected, not automatically migrated. `UInt` goes up to `i64::MAX`. Inline structures must be finite; cycles use links. The default explorer currently has Chinese controls. This is an embedded library, not a hosted service.

## What's new in 0.2

- `Blob` stores arbitrary bytes in a SQLite BLOB. JSON uses even-length lowercase hex, including `""` for zero bytes. This is just a scalar, not a file manager.
- Declare `unique("Batch.entries[].code", "Batch.entries[].region");` after the schema name inside `fields!`. A unique key on members spans every owner, including subtypes. Paths in one key must address the same physical relation. SQLite's usual NULL semantics apply.
- Read uncommitted writes with `writer.query(...)`. `writer.insert_at(...)` preserves explicit IDs in controlled imports, including forward references checked at commit. `db.snapshot(path)` makes a consistent, non-overwriting copy. `db.verify()` checks the SQLite structure and foreign keys.
- The application supplies the compiled schema on every open. Format 2 saves a 32-byte compatibility fingerprint, **not the schema descriptor**. It does not open or rewrite format 1 files. Keep the previous version to export old data before importing it into a new database.

To persist named queries without granting writes to the object database, opt into [saved queries](docs/saved.md). The plain `read_api()` mount does not expose that route.

Enable the optional `http` feature to mount the whole read API. A host that owns a `tiny_http` listener and has already authenticated its requests can dispatch them as follows:

```rust,ignore
let db = Database::open_readonly(path, &THINGS)?;
let api = db.read_api(); // defaults to /api/
for request in server.incoming_requests() {
    api.respond(request)?;
}
```

No domain converters or route list are needed. The HTTP adapter caps requests at 1 MiB and encoded responses at 16 MiB. These are not execution-memory limits. Use the read API only for people authorized to read the entire database. For other transports, use `read_api().request(method, path, bytes)` and supply your own limits and error handling.

## Development

```sh
cargo test --locked --workspace --all-features
cargo test --locked -p stuffbase-schema --no-default-features
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
```

[MIT](LICENSE)
