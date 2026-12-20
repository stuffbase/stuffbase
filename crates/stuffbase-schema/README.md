# stuffbase-schema：一份声明，两种遍历

这个 Lib 只关心**类型长什么样、一个具体值里有什么**。它是独立的 Rust 库，默认只用标准库，可选 `serde`。业务模型依赖它；它不导入业务模型、存储驱动、文件或网络接口。

```text
fields! 声明 ──rustc──┬── 普通 Rust struct ──实例.visit──▶ 路径 + 借用的叶子值
                      └── 静态 Schema ──────MODEL.walk──▶ 路径 + 字段形状
```

## 最小用法

以下为最小类型示例。

```rust
use stuffbase_schema::*;

fields! {
    pub static MODEL;
    Credit: Value { name: Token }
    Work: Abstract { title: Option<Text> }
    Note: Entity {
        work: Parent<Work>,
        authors: List<Credit>,
        reply_to: Option<Link<Note>>,
    }
}

MODEL.check()?;
let mut fields = Vec::new();
MODEL.walk("Note", |path, field| fields.push((path.to_owned(), field.shape.to_string())))?;
assert_eq!(fields[1], ("work.title".into(), "Option<Text>".into()));
assert_eq!(fields[3], ("authors[].name".into(), "Token".into()));

let note = Note {
    work: Parent(Work { title: None }),
    authors: vec![Credit { name: Token::new("灯光组")? }].into(),
    reply_to: Some(Link::new(7)),
};
let mut refs = Vec::new();
note.visit("", &mut |path, value| {
    if let Leaf::Link(target, id) = value {
        refs.push((path.to_owned(), target, id));
    }
});
assert_eq!(refs, [("reply_to".into(), "Note", 7)]);
# Ok::<(), String>(())
```

## 为什么不需要解析器

`fields!` 接收 Rust 已识别的类型片段。只重复声明字段、提取类型的 `SHAPE` 常量和转发值访问。`Value / Abstract / Entity` 由业务显式标记，不按字段名猜。`MODEL` 是编译进程序的只读结构，**加载就是借用它**，不需要启动代码注册类型或在磁盘上读取 Rust 源码。改字段后重新编译。

- `MODEL.definitions` 按声明顺序列出所有类型；`MODEL.get("Note")` 只查一个定义。
- `MODEL.check()` 检查所有声明的引用范围、父类型和内嵌递归。`MODEL.walk` 展开父对象及值对象，集合用 `[]`，遇到链接停止。要查看目标字段，再显式 `get`。类型图不会因自回复展开到无穷。
- `MODEL.walk_with_owner(root, |path, owner, field| …)` 使用相同的遍历顺序，并给出**声明该字段**的定义。例如 `Note` 下的 `authors[].name` 由 `Credit` 声明。
- `Shape` 用递归枚举保留容器嵌套顺序；不要解析展示字符串。`visit` 在具体值上输出叶子，保留每次列表出现、缺省、空列表、空集合、零、假和空文本。集合索引仅为本次遍历位置，不是身份。回调借用内容，构建路径会分配字符串，但不会复制整个对象到另一棵通用值树。
- 类型名和字段名是非空 ASCII 标识符（字母、下划线开头，后续可有数字，不接受单独的 `_`），同一作用域忽略大小写查重。命名标量、内建类型与对象类型不得重名。相邻的两层 `Option` 不能区分两种空值，检查时拒绝。

## 命名标量和结构描述

`named_scalar!(pub Badge: Token);` 生成透明元组结构，`Badge::SHAPE` 是 `Shape::Named("Badge", "Token")`，`base_atom()` 返回 `Some("Token")`。`visit` 报告 `Leaf::Named("Badge", &Leaf::Token(...))`。若内存表示与逻辑标量不同，可自行实现 `Describe` 和编解码，例如用 `Leaf::Bytes` 借用二进制表示。

开启 `serde` 后，在 `MODEL.check()?` 通过后调用 `MODEL.descriptor()`，返回 `serde_json::Value`。`definitions` 与每个定义的 `fields` 保留声明顺序；每个字段的 `shape` 包含 `kind`，容器递归给出 `inner`，引用只给出 `target`，标量给出 `name`，命名标量还给出 `base`。

## 有序列表

`List<T>` 按 `Position`（`i64`）升序保存元素，位置唯一，值可以重复。`List::default()` 是已加载的空列表；从 `Vec<T>` 转换时从 0 连续编号。`Vec<T>` 本身仍支持 `Describe`。

```rust
use stuffbase_schema::List;
let items = List::from_positioned([(10, "甲"), (-2, "乙"), (15, "甲")])?;
assert_eq!(items[0], "乙"); // 下标是排序后的序号，不是位置
assert_eq!(items.get_at(10), Some(&"甲"));
assert_eq!(items.positioned().collect::<Vec<_>>(), [(-2, &"乙"), (10, &"甲"), (15, &"甲")]);
# Ok::<(), &'static str>(())
```

`visit` 使用实际位置（如 `messages[-2]`），`resolve` 不改位置。`List::deferred()` 仅表示未加载的只读视图：`len`、`is_empty` 与迭代只统计已加载元素（0、true、无元素），`visit` 不报告空列表。**写入前必须检查 `is_deferred()` 并拒绝未加载值**，不能据此清空原列表。

## 链接与可选 Serde

`Link::local(key)` 表示临时键，`Link::new(id)` 表示已有标识。`address()` 借用地址，`id()` 对临时键返回 `None`。`visit` 分别报告 `Leaf::LocalLink`（不含前缀）和 `Leaf::Link`。在临时实例上调用 `resolve` 时，回调按目标类型与地址返回标识。列表保留重复项，集合重新去重。失败不回滚，调用者须丢弃该实例。

启用本库 `serde` feature 后，调用 `fields!` 或 `named_scalar!` 的包也须直接依赖 `serde`。生成的结构体拒绝未知字段；用 `#[derive(Default)]` 标记可默认构造的结构体，用 `#[serde(default)]` 标记允许省略的字段。链接只接受字符串 `"@key"` 或 `"1"` 到 `"9223372036854775807"` 的规范十进制，不接受数字。

列表接受普通数组或 `{"positioned":[{"position":"1700000000000000","value":"@msg"}]}`。显式位置必须是规范的有符号 64 位十进制字符串，不接受前导零、正号或 `-0`。重复位置、未知字段和越界位置均报错。连续从 0 开始的列表输出数组，其他列表按位置升序输出显式形式。未加载视图输出 `{"deferred":true}`，不接受该形式作为输入。

## 运行独立示例

在本目录执行：

```sh
cargo run --offline --example inspect -- Note
cargo run --offline --features serde --example inspect -- Note
cargo test --locked --offline
cargo test --locked --offline --features serde
cargo tree --locked --offline --edges normal
```

## 边界

- 编译期：Rust 检查字段类型、`Link<T>` 的目标类型和 `Parent<T>` 的目标类别；`MODEL.check()` 是显式的内存结构检查，不检查具体业务数据。
- `DateTime` 为原文包装，日期精度与范围另由使用方校验。
- Schema 不是输入记录。用结构体构造真实值，或通过 Serde 解码。没有动态 Rust 类型生成、外部 DSL 或通用脚本执行。
- 类型遍历用于观察和分析，不是无损编解码事件流。当前叶子访问不报告空结构体或每层 `Some` 的边界。需要无损输出时直接读取强类型对象，不从路径反推原文。
