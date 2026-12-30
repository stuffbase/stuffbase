# Named explorer queries

The default `db.read_api()` exposes just `/model`, `/query` and `/get` under its prefix. Only hosts that opt in advertise `savedQueries: true` and `savedPresentation: true` in the model and serve `/saved`. Both mounts can use a read-only object database. No bookmark table, name or view preference is added to the object file.

```rust,ignore
let saved = stuffbase::SavedQueries::open(private_directory.join("queries.sqlite"))?;
let api = db.read_api().with_saved(&saved);
// Authenticate and authorize the request first, then call api.respond(req).
```

The host selects the file, **not the client**. Keep it outside the web root in a trusted private directory. Everyone using that file can read and change the same list. Separate both datasets and authorization scopes, even if their model fingerprints match. The first successful save binds the file to a schema fingerprint; mismatches fail rather than replay old queries against a new model. Back this file up separately if needed. Names, search terms and filter values may contain sensitive information.

## Wire format

The browser can store an object-valued [group](collections.md) instead of the legacy `groups` array. The two selections and sort lists round-trip separately, including nested field order. Layout is shared. The string form of `group` is a legacy API request, not an explorer bookmark.

`GET /api/saved` returns `{"items":[...]}` newest first. The three POST actions return the complete list after the transaction. Send `Content-Type: application/json` and `X-Stuffbase-Action: saved` on writes. The HTTP adapter rejects cross-site writes when the browser supplies Fetch Metadata. Do not enable untrusted CORS origins. For other HTTP frameworks, the host must enforce equivalent protections; `request_json` is a trusted in-process API and does not inspect HTTP headers. Prefer it over reserializing a `Value` to keep nested column order intact.

```json
{
  "action":"save",
  "name":"Tools by owner",
  "layout":"table",
  "presentation":{
    "record":{
      "renderer":"workshop.tool",
      "fields":{"owner":{"fields":{"name":{"renderer":"workshop.badge"}}}}
    }
  },
  "query":{
    "class":"Tool",
    "search":"T-0",
    "filters":[{"field":"Asset.owner>Technician.name","op":"eq","value":"Alex"}],
    "groups":[],
    "select":{
      "serial":"Asset.serial",
      "owner":{"field":"Asset.owner","select":{"name":"Technician.name"}}
    },
    "sort":[{"field":"Asset.serial","dir":"asc"}],
    "offset":0
  }
}
```

Use the returned string `id` in `{"action":"rename","id":"1","name":"Assigned tools"}` or `{"action":"delete","id":"1"}`. A saved item contains `id`, `name`, `query`, `layout` and, if supplied, `presentation`. For a changed query or presentation use a new save. Previous entries are never silently overwritten. Deletion removes only the saved definition.

The contract stores **browser state**, not arbitrary HTTP bodies: `class`, optional `search`, `filters`, `groups`, `sort`, `offset` (a multiple of 40) and recursive `select`. `layout` is `list`, `grid` or `table`. The browser derives its transport options (`limit`, `cards`); transient choice lookups, open detail IDs and response rows are not part of a saved list. Nested `limit` and `offset` are kept. Numeric aliases and reserved object keys are rejected for stable JavaScript ordering. Queries are validated against the current schema without retrieving results; actual execution can still exceed runtime budgets. Up to 100 entries per file, 64 KiB per write and 1–100 characters per trimmed name.

The browser link encodes the query itself in the URL fragment. It does not refer to a saved ID and does not confer access. It still works after the named entry is removed, provided the same schema and data are available. As with any URL, be careful about browser history and copied links.

## Optional presentation

Send `presentation` only when the model advertises `savedPresentation: true`. It is a sibling of `query` on `save`, never part of a query, `rename` or `delete`. Existing stores need no migration. Old items and new saves without presentation omit the key rather than returning `null`. The 64 KiB limit covers the **entire** write, including presentation.

- `presentation` contains `record`, `group`, or both, each a node. The roots describe record and group views independently.
- A node contains at least one of `renderer`, `fields`, or (below the root only) `layout: "grid"` for a nested page; omission keeps its list layout. A renderer is an ID matching `^[a-z][a-z0-9._-]{0,63}$`. Stuffbase checks its syntax only; the server neither looks up nor executes plugins.
- `fields` is a nonempty object mapping aliases to child nodes. As in a saved `select`, aliases must be nonblank, contain no control characters and fit in 128 UTF-8 bytes. Canonical unsigned decimal keys (e.g. `0`, `12`) and the names `__proto__`, `prototype`, `constructor` and `$serde_json::private::RawValue` are forbidden. The server does not require an alias to occur in a specific selection.
- Both roots count toward one limit of 256 nodes. Roots are at depth 0; the deepest allowed node is at depth 8. Duplicate keys, unknown properties, empty objects, arrays and `null` are invalid throughout.
