# Collection fields and record fields

Hosts advertise `groupProjection: true` on `/api/model`. In the [workshop](../examples/workshop/README.md), this query lists cabinets by number of tools. It does not change the root class to Cabinet. When a cabinet is opened, it lists just its tools, ordered by serial.

```json
{
  "class": "Tool",
  "group": {
    "by": ["<Cabinet.contents[Cabinet]"],
    "select": {
      "cabinet": {
        "field": "<Cabinet.contents[Cabinet]",
        "select": {
          "serial": "Asset.serial",
          "owner": {"field": "Asset.owner", "select": {"name": "Technician.name"}}
        }
      },
      "tools": "$count"
    },
    "sort": [{"field":"$count","dir":"desc"}]
  },
  "select": {"code":"Asset.serial","enabled":"Tool.enabled"},
  "sort": [{"field":"Asset.serial","dir":"asc"}]
}
```

`filters` and `search` address the root records. The engine validates both projections and orders, even if one result shape is not returned. `limit` and `offset` apply to the **result** page, not to records before grouping. `total` counts matching records, not buckets. Groups can overlap for multi-valued fields.

* `grouped: true`: every group has `data`, `count`, `parts` and replayable `filters`. No record samples are loaded. Omit `group.select` for the raw axes and `$count`; `{}` yields empty `data`. The parts and predicates still identify the group. Projection is not access control.
* `grouped: false`: the result is records using the root projection and order, including when adaptive clustering has no useful split. A missing root `select` retains the API's full-object behavior; Web sends `{}` unless fields were chosen.
* `group.by` is a nonempty array of distinct groupable paths. A scalar group selection references one of those paths or `$count`. Continuous keys have inclusive `{lower,upper}` bounds even for singletons. An absent key is null; `parts` distinguishes missing and empty scopes. Link IDs are decimal strings. Link expansions can narrow `class` and use recursive `select`; the key itself is one object, not a pageable collection. Nested relations can be filtered, sorted and paged normally. Names never affect grouping identity.
* `group.sort` orders by `$count` or `groupSortable` axis keys, not output aliases. Continuous axes compare lower bounds ascending or upper bounds descending. Root `sort` always addresses sortable record fields. Each projection has the normal selection limits, shared across all returned rows and nested aliases in that projection.

To drill, append the selected group's entire `filters` array without merging member scopes. Retain only continuous axes, removing dependent group selections and sorts. Remove `group` when no axes remain. Reset offset to zero. To expand the current range without drilling a particular bucket, remove `group` without adding predicates. Do not infer a filter from display names.

The old `groups` array keeps its original grouped ordering and sample behavior. Legacy `group: "field"` is still available to API clients. Do not mix forms. When upgrading Web, deploy the server first. Existing grouped bookmarks are translated at read time, not rewritten.
