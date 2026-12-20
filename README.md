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
cargo run --locked --example workshop
```

Open the printed loopback URL. No Node.js, frontend build, account, or external storage required. The [workshop](examples/workshop/README.md) uses an in-memory database and synthetic data. Stop with Ctrl+C. Without the sibling checkout, the example serves just the read API.

The interesting part is [the entire schema](examples/workshop/schema.rs). `Tool` and `Cabinet` inherit `Asset`. An asset's location and an inspection station share the **same** `Location` value type. A loan can refer to either kind of asset. The explorer reads the schema over HTTP; it contains no workshop-specific code.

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

## Development

```sh
cargo test --locked --workspace
cargo test --locked -p stuffbase-schema --no-default-features
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
```

[MIT](LICENSE)
