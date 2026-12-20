# Typed backlinks and nested selections

Use the [workshop](../examples/workshop/README.md) for these examples. Paths are *schema keys*, not SQL or JSON paths. Discover them in `GET /api/model` → `classes[].fields`. `definitions` remains the original declaration graph; do not include reverse fields in writes. No new HTTP route or database migration is required.

## Paths

| Start | Key | Meaning |
|---|---|---|
| Tool | `Asset.owner` | The forward link declared on the parent |
| Tool | `Asset.owner>Technician.name` | Its target's name, or null |
| Technician | `<Asset.owner[Asset]` | All distinct assets pointing here via **owner** |
| Technician | `<Asset.owner[Tool]` | Only tools (including any subtypes) |
| Technician | `<Asset.owner[Tool].count` | Number of distinct tools, including zero |
| Technician | `<Asset.owner[Tool]>Asset.location.room` | A multi-valued path through those tools |

The `<` prefix reverses the field; `[Source]` restricts the referring type. Use the **declaring** field, not a copied property on a subclass. The model includes `reverse: {field, declared, source}` on each virtual link and count. A link targeting an abstract class is also discoverable on instances of its descendants. Multiple roles and multiple fields pointing to the same object remain separate. Two occurrences of a link in the same owner's list yield one reverse reference, not two. In forward list expansions both positions are retained.

Reverse paths work with `filters`, `choices`, `groups`, and same-member blocks. Sort on a scalar or a count, never an ambiguous multi-valued field. For example, find technicians who own **one tool that is both enabled and in the north**, then sort by *all* their tools:

```json
{
  "class":"Technician",
  "filters":[{"field":"<Asset.owner[Tool]","member":[
    {"field":"<Asset.owner[Tool]>Tool.enabled","op":"eq","value":"true"},
    {"field":"<Asset.owner[Tool]>Asset.location.room","op":"eq","value":"北区"}
  ]}],
  "sort":[{"field":"<Asset.owner[Tool].count","dir":"desc"}]
}
```

Without `member`, the two tests may match different tools. As with forward relations, the root filter selects owners; it does not trim their groups or nested results. Use nested `filters` when you want to restrict the returned children. To drill into a group, append the returned `filters` to your query rather than parsing its caption.

## Select a shape

`POST /api/get` still accepts an array of IDs and returns full records in order. Its **object** form takes exactly `id` and `select` and returns one projected object. Use decimal strings for input IDs so large IDs survive JavaScript round trips. Here is a request for Alex (#5):

```json
{
  "id":"5",
  "select":{
    "person":"Technician.name",
    "inventory":"<Asset.owner[Asset].count",
    "tools":{
      "field":"<Asset.owner[Tool]",
      "filters":[{"field":"Tool.enabled","op":"eq","value":"true"}],
      "sort":[{"field":"Asset.serial","dir":"desc"}],
      "offset":0,"limit":1,
      "select":{
        "code":"Asset.serial",
        "partner":{"field":"Tool.partner","select":{"code":"Asset.serial"}}
      }
    }
  }
}
```

```json
{
  "id":5,"type":"Technician","data":{
    "person":"Alex","inventory":3,
    "tools":{"total":2,"more":true,"items":[
      {"id":2,"type":"Tool","data":{"code":"T-02","partner":{"id":1,"type":"Tool","data":{"code":"T-01"}}}}
    ]}
  }
}
```

In Rust, deserialize the **inner** selection into `stuffbase::Select` and call `sb.get_selected(id, &select)` or `writer.get_selected(id, &select)`. In `POST /api/query` use the same `select` with `class` and optional `ids`, filters, sorting or search. Root pagination is independent of each parent's nested page. `select` cannot be combined with `cards:true`, `choices` or legacy `group`. With `groups`, it shapes each group's `samples` and any terminal record page, without changing group counts or replay predicates.

- The `select` object maps output aliases to scalar paths or expansions. `{}` asks only for `id`, `type` and empty `data`. A scalar link yields its decimal ID string; expanding the link retrieves the related object. A single link that is absent or fails its nested filters yields `null` and cannot take sort or pagination options.
- Each expansion requires a direct `field` and a `select`. A compatible `class` can narrow the target to a subtype. Use another nested selection for the next hop. An expansion over a collection returns `{items,total,more}` per parent, in stored position order for lists or ID order for backlinks unless sorted. `total` is after the nested filter and before pagination. An absent optional collection returns `null`; a present empty one gives a zero-item page.
- Scalars behind single links, nested value fields and collection counts can be projected. This version does not project arbitrary scalar lists or expand links through multiple local collection layers or nullable link **elements**. Request full objects for those shapes. Invalid selections are rejected even on an empty result page.
- `model.select` advertises the limits: depth 4, 128 entries across the selection, 128 UTF-8 bytes per alias, 4,096 records including repeated children, and 8 MiB of projected JSON. Nested pages default to 40 and cap at 100. Large responses can also hit the HTTP adapter's independent limit. Neither limit bounds the work needed to sort all matching rows.

The compiler resolves every field against the schema, binds values, and executes the root and child batches on one snapshot. A relationship's children are fetched for all parents together. These are projections, not access control: only expose the read API to users authorized to read the full database.
