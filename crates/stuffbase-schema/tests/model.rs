use stuffbase_schema::*;

named_scalar!(pub Badge: Token);
fields! {
    pub static MODEL;
    Credit: Value { code: Badge }
    Work: Abstract { title: Text }
    Note: Entity {
        work: Parent<Work>,
        credits: Option<List<Set<Credit>>>,
        reply_to: Link<Note>,
    }
}

#[test]
fn named_scalars_keep_their_base_and_logical_name() {
    MODEL.check().unwrap();
    assert_eq!(Badge::SHAPE.base_atom(), Some("Token"));
    assert_eq!(Badge::SHAPE.to_string(), "Badge");
    let credit = Credit {
        code: Badge(Token::new("A1").unwrap()),
    };
    credit.visit("", &mut |path, leaf| {
        assert_eq!(path, "code");
        assert_eq!(leaf, Leaf::Named("Badge", &Leaf::Token("A1")));
    });
    let mut paths = vec![];
    MODEL
        .walk_with_owner("Note", |path, owner, _| {
            paths.push((path.to_owned(), owner.name))
        })
        .unwrap();
    assert_eq!(
        paths,
        [
            ("work".into(), "Note"),
            ("work.title".into(), "Work"),
            ("credits".into(), "Note"),
            ("credits[][].code".into(), "Credit"),
            ("reply_to".into(), "Note")
        ]
    );
}

#[cfg(feature = "serde")]
#[test]
fn descriptor_is_structured_ordered_and_does_not_follow_links() {
    use serde_json::{from_value, json, to_value};
    assert!(from_value::<Badge>(json!(" A1")).is_err());
    assert_eq!(to_value(Badge(Token::new("A1").unwrap())).unwrap(), "A1");
    assert_eq!(
        MODEL.descriptor(),
        json!({"definitions": [
            {"name":"Credit", "kind":"value", "fields":[
                {"name":"code", "shape":{"kind":"named", "name":"Badge", "base":"Token"}}
            ]},
            {"name":"Work", "kind":"abstract", "fields":[
                {"name":"title", "shape":{"kind":"atom", "name":"Text"}}
            ]},
            {"name":"Note", "kind":"entity", "fields":[
                {"name":"work", "shape":{"kind":"parent", "target":"Work"}},
                {"name":"credits", "shape":{"kind":"option", "inner":{"kind":"list", "inner":{"kind":"set", "inner":{"kind":"object", "target":"Credit"}}}}},
                {"name":"reply_to", "shape":{"kind":"link", "target":"Note"}}
            ]}
        ]})
    );
}

#[test]
fn unique_keys_reference_scalar_leaves_in_one_declared_relation() {
    fields! {
        pub static KEYS;
        unique("Record.credits[][].code");
        unique("Record.tags[]");
        unique("Record.author", "Record.details.code");
        unique("Root.name");
        Root: Abstract { name: Text }
        Detail: Value { code: Badge }
        Record: Entity {
            root: Parent<Root>, author: Option<Link<Record>>, details: Detail,
            credits: Option<List<Set<Detail>>>, tags: Set<Text>
        }
    }
    KEYS.check().unwrap();
    #[cfg(feature = "serde")]
    assert_eq!(KEYS.descriptor()["unique"], serde_json::json!(KEYS.unique));

    let invalid: &[&'static [&'static [&'static str]]] = &[
        &[&[]],
        &[&["Record.author", "Record.author"]],
        &[&["Record.author", "Root.name"]],
        &[&["Record.author", "Record.tags[]"]],
        &[&["Record.credits[][].code", "Record.tags[]"]],
        &[&["Record.root.name"]],
        &[&["Detail.code"]],
        &[&["Record.author.details.code"]],
        &[&["Record.details"]],
        &[&["Record.credits[].code"]],
        &[&["Record.tags"]],
        &[&["Record.unknown"]],
        &[&["Root.name); DROP TABLE entities; --"]],
    ];
    for &unique in invalid {
        let schema = Schema {
            definitions: KEYS.definitions,
            unique,
        };
        assert!(schema.check().is_err(), "accepted {unique:?}");
    }
}

#[test]
fn invalid_shapes_fail_before_interpretation() {
    fields! {pub static CYCLE; Bad: Value { next: List<Bad> } }
    fields! {pub static TWO; Root: Abstract { title: Text } Both: Entity {a: Parent<Root>,b: Parent<Root>} }
    fields! {pub static OPEN; Missing: Entity { other: Link<Note> } }
    assert!(CYCLE.check().unwrap_err().contains("recursive"));
    assert!(TWO.check().unwrap_err().contains("parent"));
    assert!(OPEN.check().unwrap_err().contains("missing link target"));
}

#[test]
fn parent_chains_must_be_acyclic_even_without_an_entity_root() {
    static CYCLE: Schema = Schema {
        unique: &[],
        definitions: &[
            Definition {
                name: "First",
                kind: Kind::Abstract,
                fields: &[Field {
                    name: "next",
                    shape: Shape::Parent("Second"),
                }],
            },
            Definition {
                name: "Second",
                kind: Kind::Abstract,
                fields: &[Field {
                    name: "next",
                    shape: Shape::Parent("First"),
                }],
            },
        ],
    };
    assert!(CYCLE.check().unwrap_err().contains("recursive"));
}

#[test]
fn handwritten_schemas_are_checked_too() {
    use Shape::*;
    static LOOP: Shape = List(&LOOP);
    macro_rules! invalid {
        ($name:literal, $($field:literal => $shape:expr),*) => {{
            static SCHEMA: Schema = Schema { unique: &[], definitions: &[
                Definition { name: "Inner", kind: Kind::Value, fields: &[] },
                Definition { name: "Root", kind: Kind::Abstract, fields: &[] },
                Definition { name: $name, kind: Kind::Entity, fields: &[$(Field { name: $field, shape: $shape }),*] },
            ] };
            assert!(SCHEMA.check().is_err());
        }};
    }
    invalid!("Inner",);
    invalid!("Text",);
    invalid!("9a",);
    invalid!("A", "" => Atom("UInt"));
    invalid!("A", "bad.name" => Atom("Text"));
    invalid!("A", "bad[]" => Atom("Text"));
    invalid!("A", "x" => Atom("Bool"), "X" => Atom("UInt"));
    invalid!("A", "x" => Link("Inner"));
    invalid!("A", "x" => Object("Root"));
    invalid!("A", "x" => Parent("Inner"));
    invalid!("A", "x" => Option(&Parent("Root")));
    invalid!("A", "x" => List(&Option(&Option(&Atom("Text")))));
    invalid!("A", "x" => Atom("Unknown"));
    invalid!("A", "x" => Named("Code", "Unknown"));
    invalid!("A", "x" => Named("Root", "Token"));
    invalid!("A", "x" => Named("Code", "UInt"), "y" => Set(&Named("Code", "Token")));
    invalid!("A", "x" => List(&LOOP));
}
