use stuffbase_schema::*;

fields! {
    pub static MODEL;
    #[derive(Default)]
    Base: Abstract { #[serde(default)] peers: Set<Link<Node>> }
    Node: Entity {
        #[serde(default)] base: Parent<Base>,
        #[serde(default)] edges: List<Option<Link<Node>>>,
    }
}

#[test]
fn resolve_rewrites_both_addresses_and_preserves_list_occurrences() {
    let key = Token::new("节点").unwrap();
    let local = Link::local(key.clone());
    assert_eq!(local.id(), None);
    assert_eq!(local.address(), &Address::Local(key));
    let mut node = Node {
        base: Parent(Base {
            peers: [local.clone(), Link::new(42)].into(),
        }),
        edges: vec![None, Some(local.clone()), Some(local)].into(),
    };
    let mut paths = Vec::new();
    node.visit("", &mut |p, leaf| {
        if let Leaf::LocalLink("Node", "节点") = leaf {
            paths.push(p.to_owned());
        }
    });
    assert_eq!(paths, ["base.peers[0]", "edges[1]", "edges[2]"]);
    let mut calls = 0;
    node.resolve(&mut |name, _| {
        assert_eq!(name, "Node");
        calls += 1;
        Ok::<_, ()>(7)
    })
    .unwrap();
    assert_eq!(calls, 4);
    assert_eq!(node.base.peers, Set::from([Link::new(7)]));
    assert_eq!(
        node.edges,
        List::from(vec![None, Some(Link::new(7)), Some(Link::new(7))])
    );
    assert_eq!(node.resolve(&mut |_, _| Err("stop")), Err("stop"));
}

#[cfg(feature = "serde")]
mod wire {
    use super::*;
    use serde_json::{from_str, from_value, json, to_value};

    #[test]
    fn only_canonical_strings_are_links() {
        for s in ["@节点", "1", "9007199254740993", "9223372036854775807"] {
            let link: Link<Node> = from_value(json!(s)).unwrap();
            assert_eq!(to_value(link).unwrap(), s);
        }
        for s in [
            "",
            "@",
            "@ key",
            "@key ",
            "key",
            "0",
            "01",
            "+1",
            "-1",
            "1 ",
            "1.0",
            "1e2",
            "9223372036854775808",
        ] {
            assert!(from_value::<Link<Node>>(json!(s)).is_err(), "{s}");
        }
        for input in ["1", "null", "true", "[]", "{}"] {
            assert!(from_str::<Link<Node>>(input).is_err());
        }
        for id in [0, i64::MAX as u128 + 1] {
            assert!(to_value(Link::<Node>::new(id)).is_err());
        }
    }

    #[test]
    fn defaults_transparency_and_unknown_fields() {
        let node: Node = from_str("{}").unwrap();
        assert_eq!(
            to_value(node).unwrap(),
            json!({"base":{"peers":[]},"edges":[]})
        );
        let node: Node = from_value(json!({"base":{"peers":["@a", "@a", "1"]}})).unwrap();
        assert_eq!(node.base.peers.iter().count(), 2);
        assert!(from_value::<Node>(json!({"base":{"unknown":1}})).is_err());
        assert!(from_value::<Node>(json!({"unknown":1})).is_err());
    }

    #[test]
    fn atoms_are_lossless_or_rejected() {
        for s in ["", " a", "a\n", "\u{3000}a"] {
            assert!(from_value::<Token>(json!(s)).is_err());
            assert_eq!(from_value::<Text>(json!(s)).unwrap(), s);
            assert_eq!(from_value::<DateTime>(json!(s)).unwrap().0, s);
        }
    }
}
