# Workshop · one schema, two ways to explore it

From the repository root, run `cargo run --locked --features http --example workshop`. For the browser, place [stuffbase-web](https://github.com/stuffbase/stuffbase-web) next to this repository, or pass an explicit directory: `cargo run --locked --features http --example workshop -- /path/to/stuffbase-web/public`.

1. Open the printed URL. **Asset** shows two tools and one cabinet. The parent is abstract; the three concrete records are not copies.
2. Select **Tool**. Open **T-02** (Tool #2), expand `inspections` and follow `partner` to Tool #1. The same `Location` structure appears in the tool and inside each inspection.
3. Return to the list, click **分组** (+), and choose `location.room`. Switch to the grid to see one cover per room. Select a room, then use browser Back to return.
4. Select **Technician** → **Technician #5**. Under **反向引用**, expand **Asset · owner**. Alex owns three assets. Select **Tool** to see just two, choose `location.room` as the preview, then sort by `serial` descending. **查看全部** opens those two tools as an ordinary filtered list. Technician #6 has none.

5. In the tool list open **字段**, select `serial`, expand `owner`, check `name` and apply. Try table view, then click the star by the title. Change type and reopen the named query from the sidebar. Its address contains the selection, not a local favorite ID.

See [typed backlinks and projections](../../docs/relations.md) and [saved queries](../../docs/saved.md) for the corresponding JSON requests. The demonstration uses a temporary query store unless `STUFFBASE_DEMO_SAVED` points to a private persistent file outside the static directory. Do not reuse production files for this sample.

## Try a query without the browser

Set `BASE` to the printed URL. The port changes each time.

```sh
curl "$BASE/api/model"
curl "$BASE/api/query" -H 'Content-Type: application/json' -d '{
  "class": "Tool",
  "filters": [{"field":"Tool.inspections", "member":[
    {"field":"Tool.inspections[].station.room", "op":"eq", "value":"北区"},
    {"field":"Tool.inspections[].level", "op":"eq", "value":"9"}
  ]}]
}'
```

Only **T-02** passes. T-01 also has an inspection in the north and a level-9 reading, but they are **different inspections**. Move the two conditions out of `member` into the top-level `filters` array to match both tools.

To follow a link, try the field `Loan.equipment>Asset.serial` on `Loan`. To group by room, use `{"class":"Asset","groups":["Asset.location.room"],"cards":true}`. Each group includes `filters` to replay on the same class. All data comes from [schema.rs](schema.rs) and disappears on exit.
