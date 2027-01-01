# stuffbase · SQLite 对象数据库

一个 Rust 库，一份编译期类型定义。`stuffbase::schema` 重导出内部的 `stuffbase-schema`；使用时保留 crates 子目录。应用依赖 `stuffbase` 和 `serde`（带 `derive` 特性，用于宏生成的序列化代码），需要构造 JSON 查询时再使用 `serde_json`。默认存储不需要外部服务、应用配置或独立构建步骤。

```rust
use stuffbase::{schema::*, Database};
named_scalar!(pub Code: Token);
fields! {
    pub static INVENTORY;
    PositionInfo: Value { aisle: Token, bin: UInt }
    Goods: Abstract { code: Code }
    Part: Entity {
        goods: Parent<Goods>,
        stock: List<PositionInfo>,
        substitute: Option<Link<Part>>,
    }
}

let mut db = Database::memory(&INVENTORY)?;
let part = Part {
    goods: Parent(Goods { code: Code(Token::new("P-1").unwrap()) }),
    stock: vec![PositionInfo { aisle: Token::new("A").unwrap(), bin: 7 }].into(),
    substitute: None,
};
let id = db.insert(&part)?;
assert_eq!(db.read::<Part>(id)?, part);
let result = db.request("POST", "/api/query", br#"{
    "class":"Part", "filters":[{"field":"Part.stock[].bin","op":"eq","value":"7"}],
    "sort":[{"field":"Goods.code","dir":"asc"}]
}"#)?;
assert_eq!(result["total"], 1);
# Ok::<(), anyhow::Error>(())
```

## 独立运行

在 workspace 根目录运行：

```sh
cargo test --locked -p stuffbase
cargo run --locked -p stuffbase --features http --example workshop
```

[车间样例](examples/workshop/schema.rs) 只声明一次 `Location`，同时用于资产的位置和检查记录中的工位。`Asset` 是抽象类，`Tool` 与 `Cabinet` 继承它，`Loan` 可以指向任一子类。样例只启动一个绑定 127.0.0.1 随机端口的进程，输出 API 地址；数据仅存于内存，Ctrl+C 即结束。用配套 Web 的 `cargo run --features http --example workshop -- ../stuffbase-web/public` 可直接浏览，不需要自定义视图。演示服务不提供身份验证，不用于真实数据。

## 写入和存储

- `Database::memory(&SCHEMA)` 或 `Database::create(path, &SCHEMA)` 新建。`open`、`open_readonly` 要求格式标记和声明图一致；不自动修改已有数据库，声明改变需显式迁移。版本 2 只保存 32 字节结构指纹，不保存完整声明图；不直接打开版本 1，请先用原版导出。`snapshot` 输出一致性副本且不覆盖目标，`verify` 检查结构与外键。
- `insert`、`replace` 支持类型化对象；`transaction` 闭包可通过 `Writer` 的 `insert_data`、`replace_data` 传入类型名和数据对象。闭包返回错误时回滚，便于在同一事务中执行应用校验。替换必须保持具体类型，默认不提供硬删除或任意 SQL 的 HTTP 入口。
- `Value` 按路径内联；`Parent` 只指向抽象类，父子表共享实体 ID。`Link` 以规范正整数十进制字符串传输，在提交时由目标类型表外键检查。循环引用允许，循环内联定义不允许。`UInt` 上限是 `i64::MAX`。`Token` 非空且不能带首尾空白。`DateTime` 保留精度。`Option` 允许缺省或 `null`，禁止直接嵌套两层 `Option`。
- `List` 可以重复，数组表示从零连续的位置，亦可用 `{"positioned":[{"position":"-2","value":...}]}` 表示带符号的稀疏位置。`Set` 无序，动态数据入口拒绝重复成员；类型化 `Set` 在构造时已去重。嵌套集合按父成员关联；缺失容器、空容器、缺失成员互不等同。
- 已有应用可实现 `storage::Adapter` 和 `query::Adapter`，复用 DDL、行映射和同一查询执行器，同时自管事务、校验和兼容布局。低层 `write_with` 接受**已校验**的规范数据，不能直接暴露给外部输入。适配器 SQL 是可信编译期代码，禁止拼接来自请求的值。

- `Blob` 是任意二进制值，JSON 使用偶数长度的小写十六进制，空字节与缺失值不同。集合成员上的 `unique("Batch.entries[].code", "Batch.entries[].region");` 跨全部拥有者生效。`Writer::query` 可读取本事务的修改；`insert_at` 允许离线导入保留正整数 ID。

## 只读协议

`group: {by, select, sort}` 独立指定集合的维度、字段与顺序。集合字段来自分组键和 `$count`；引用键可以递归展开。根 `select` 和 `sort` 只控制记录。连续量自然终止时直接用记录配置，不需要移除分组；「完全展开」则主动清除分组，保留筛选。参见[示例与回放语义](docs/collections.md)。

业务库始终只读。需要「已保存的查询」时，宿主可选择单独的私有路径，用 `let saved = stuffbase::SavedQueries::open(path)?;` 和 `db.read_api().with_saved(&saved)` 挂载 `/api/saved`。同一保存库的使用者可以互相查看、重命名和移除保存项，必须按数据集和授权范围隔离。保存的是查询条件、字段顺序和布局，不是数据快照。参见[协议、示例和权限边界](docs/saved.md)。

`Link` 自动生成反向引用，不改表、不加反向业务字段。例如 `Asset.owner` 指向 `Technician`，从后者选择 `<Asset.owner[Tool]` 就只看工具；`.count` 可排序，`>Asset.location.room` 可继续筛选与分组。`GET /api/model` 中字段的 `reverse` 表明声明字段、声明类和来源类型。

`POST /api/get` 仍接受原来的 ID 数组。也可以传 `{"id":"5","select":{"name":"Technician.name","tools":{"field":"<Asset.owner[Tool]","limit":5,"select":{"code":"Asset.serial"}}}}` 只取一个对象的指定字段。`POST /api/query` 接受同一份 `select`，先筛选根对象，再分别对每个父对象的关联集合筛选、排序、分页。省略 `select` 仍返回完整对象。展开有深度、数量和体积限制，详见[查询协议与示例](docs/relations.md)。

打开 `http` 特性即可将已认证的请求直接交给 `db.read_api().respond(req)`。宿主无需枚举路由或重写数据。HTTP 适配器按请求 1 MiB、响应 16 MiB 限制传输量，不限制执行中的内存。仅给可完整读取此库的用户开放。

宿主将方法、路径和 JSON 字节传给 `Database::request`，返回 JSON 值。宿主负责鉴权、同源策略、请求与响应限制、错误脱敏。独立界面只依赖以下三个入口：

| 请求 | 含义 |
| --- | --- |
| `GET /api/model` | `definitions` 递归声明图，`classes` 查询字段及能力，`limits` 查询上限 |
| `POST /api/get` | ID 数组，最多 500 个，保序返回 `{id,type,data}` 对象 |
| `POST /api/query` | `class`、`filters`、`groups`、`sort`、`search`、`offset`、`limit`；`choices` 请求范围内的候选 |

查询根必须是实体或抽象类。用声明类限定字段，例如 `Asset.serial`；沿 Link 用 `>`，如 `Loan.equipment>Asset.serial`。`Tool.inspections[].station.room` 和 `Tool.inspections[].level` 可以用 `{"field":"Tool.inspections","member":[...]}` 要求同一成员命中。多值路径不能直接排序。命名值 `named` 保留应用名称，查询 `kind` 是底层标量。`scopes` 提供本段由外到内的集合边界，引用跳数和集合深度分别限制。

要查找车间样例中序列号以 `-01` 或 `-02` 结尾的资产，可向 `POST /api/query` 发送：

```json
{"class":"Asset","filters":[{"field":"Asset.serial","op":"suffixAny","value":"-01,-02"}]}
```

`suffixAny` 适用于 `Text`、`Token` 及以它们为基础的命名标量。`value` 是单个字符串，用半角逗号分隔 1 至 16 个不重复的非空后缀，不接受 `end`。每项最多 128 个 UTF-8 字节，首尾不能有空白，任何位置都不能有控制字符。匹配区分大小写，`.`、`%`、`_` 和 Unicode 字符都按字面精确比较，不做规范化或类型转换；缺失值不匹配。同一条件可用于 `member` 和关联选择，在计数、分组和分页前生效。请求大小限制不变。

新代码使用 `groups` 数组。计数按根实体去重，组可以重叠；下钻时追加该组完整的 `filters`，不能从显示标签或样本推测条件。`cards:true` 提供页面对象与组内样本，默认投影为普通对象，宿主可实现自己的投影。`group` 单字段形式仅用于旧客户端。查看[跨类型读写、事务、分组回放及边界测试](tests/independent.rs)。
