use stuffbase_schema::*;

fields! { pub static MODEL; Item: Entity { title: Text } }

#[test]
fn rank_and_position_are_distinct() {
    let list = List::from_positioned([(12, 4), (-7, 4), (0, 9)]).unwrap();
    assert_eq!(list.len(), 3);
    assert!(!list.is_empty());
    assert_eq!(list[0], 4);
    assert_eq!(list.get_at(0), Some(&9));
    assert_eq!(list.get_at(1), None);
    assert_eq!(
        list.positioned().collect::<Vec<_>>(),
        [(-7, &4), (0, &9), (12, &4)]
    );
    let mut seen = Vec::new();
    for value in &list {
        seen.push(*value);
    }
    assert_eq!(seen, [4, 9, 4]);
    assert!(List::from_positioned([(3, 1), (2, 2), (3, 3)]).is_err());
    assert_eq!(
        List::from(seen).positioned().collect::<Vec<_>>(),
        [(0, &4), (1, &9), (2, &4)]
    );
}

#[test]
fn deferred_is_not_a_loaded_empty_list() {
    let empty = List::<Link<Item>>::default();
    let mut deferred = List::deferred();
    assert_ne!(empty, deferred);
    assert!(!empty.is_deferred());
    assert!(empty.is_empty());
    let mut count = 0;
    empty.visit("", &mut |_, leaf| {
        assert_eq!(leaf, Leaf::EmptyList);
        count += 1;
    });
    assert_eq!(count, 1);
    assert_eq!(deferred.len(), 0);
    assert!(deferred.is_empty());
    assert_eq!(deferred.get_at(0), None);
    assert_eq!(deferred.iter().count(), 0);
    deferred.visit("", &mut |_, _| panic!("not loaded"));
    deferred.resolve(&mut |_, _| Err(())).unwrap();
    assert!(deferred.is_deferred());
}

#[test]
fn visit_and_resolve_preserve_positions_and_duplicates() {
    let values = vec![Link::<Item>::new(5), Link::new(6)];
    let mut list =
        List::from_positioned([(-2, values[0].clone()), (80, values[1].clone())]).unwrap();
    assert_eq!(List::<Link<Item>>::SHAPE, Vec::<Link<Item>>::SHAPE);
    let mut paths = Vec::new();
    values.visit("v", &mut |p, _| paths.push(p.to_owned()));
    list.visit("l", &mut |p, _| paths.push(p.to_owned()));
    assert_eq!(paths, ["v[0]", "v[1]", "l[-2]", "l[80]"]);
    list.resolve(&mut |_, _| Ok::<_, ()>(8)).unwrap();
    assert_eq!(
        list.positioned()
            .map(|(p, v)| (p, v.id()))
            .collect::<Vec<_>>(),
        [(-2, Some(8)), (80, Some(8))]
    );
}

#[cfg(feature = "serde")]
mod wire {
    use super::*;
    use serde_json::{from_str, from_value, json, to_value};

    #[test]
    fn sparse_and_dense_round_trip() {
        let dense = json!(["@msg", "@msg"]);
        let list: List<Link<Item>> = from_value(dense.clone()).unwrap();
        assert_eq!(list.get_at(1), Some(&list[0]));
        assert_eq!(to_value(list).unwrap(), dense);
        let min = json!({"position":i64::MIN.to_string(),"value":"@msg"});
        let max = json!({"position":i64::MAX.to_string(),"value":"@msg"});
        let list: List<Link<Item>> = from_value(json!({"positioned":[max,min]})).unwrap();
        assert_eq!(list.get_at(i64::MIN), list.get_at(i64::MAX));
        assert_eq!(to_value(&list).unwrap(), json!({"positioned":[min,max]}));
        assert_eq!(
            from_value::<List<Link<Item>>>(to_value(&list).unwrap()).unwrap(),
            list
        );
        let list: List<Option<u8>> =
            from_value(json!({"positioned":[{"value":null,"position":"0"}]})).unwrap();
        assert_eq!(to_value(list).unwrap(), json!([null]));
    }

    #[test]
    fn deferred_is_output_only() {
        let view = to_value(List::<u8>::deferred()).unwrap();
        assert_eq!(view, json!({"deferred":true}));
        assert!(from_value::<List<u8>>(view).is_err());
        assert_eq!(to_value(List::<u8>::default()).unwrap(), json!([]));
    }

    #[test]
    fn reject_noncanonical_or_out_of_range_positions() {
        for p in [
            "",
            "-0",
            "01",
            "-01",
            "+1",
            "1.0",
            "1e1",
            " 1",
            "1 ",
            "9223372036854775808",
            "-9223372036854775809",
        ] {
            let input = json!({"positioned":[{"position":p,"value":1}]});
            assert!(from_value::<List<u8>>(input).is_err(), "{p}");
        }
    }

    #[test]
    fn reject_invalid_shapes_and_duplicates() {
        for input in [
            r#"null"#,
            r#"{}"#,
            r#"{"deferred":false}"#,
            r#"{"positioned":[],"deferred":true}"#,
            r#"{"positioned":[],"positioned":[]}"#,
            r#"{"positioned":[["1",2]]}"#,
            r#"{"positioned":[{"position":1,"value":2}]}"#,
            r#"{"positioned":[{"position":"1"}]}"#,
            r#"{"positioned":[{"value":1}]}"#,
            r#"{"positioned":[{"position":"1","value":2,"other":0}]}"#,
            r#"{"positioned":[{"position":"1","position":"2","value":2}]}"#,
            r#"{"positioned":[{"position":"1","value":null,"value":2}]}"#,
            r#"{"positioned":[{"position":"1","value":1},{"position":"1","value":2}]}"#,
        ] {
            assert!(from_str::<List<Option<u8>>>(input).is_err(), "{input}");
        }
    }
}
