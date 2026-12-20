//! A completely separate application. No type is supplied by the browser.
use stuffbase::{schema::*, Database};

named_scalar!(pub Serial: Token);

fields! {
    pub static WORKSHOP;
    Location: Value { room: Token, shelf: UInt }
    Reading: Value { station: Location, level: UInt, passed: bool }
    Asset: Abstract {
        serial: Serial,
        received: DateTime,
        location: Option<Location>,
        owner: Option<Link<Technician>>,
    }
    Tool: Entity {
        asset: Parent<Asset>,
        enabled: bool,
        inspections: List<Reading>,
        tags: Set<Token>,
        partner: Option<Link<Tool>>,
    }
    Cabinet: Entity { asset: Parent<Asset>, contents: List<Link<Asset>> }
    Loan: Entity { equipment: Link<Asset>, comment: Text }
    Technician: Entity { name: Token }
}

pub fn seed(db: &mut Database<'_>) -> anyhow::Result<()> {
    let location = |n| Location {
        room: Token::new(if n == 1 { "北区" } else { "南区" }).unwrap(),
        shelf: n,
    };
    let asset = |serial: &str, n| {
        Parent(Asset {
            serial: Serial(Token::new(serial).unwrap()),
            received: DateTime("2025-04-03".into()),
            location: Some(location(n)),
            owner: None,
        })
    };
    db.transaction(|w| {
        let mut tool = Tool {
            asset: asset("T-01", 1),
            enabled: true,
            partner: None,
            tags: [Token::new("precision").unwrap()].into_iter().collect(),
            inspections: vec![
                Reading {
                    station: location(1),
                    level: 3,
                    passed: true,
                },
                Reading {
                    station: location(2),
                    level: 9,
                    passed: false,
                },
            ]
            .into(),
        };
        let first = w.insert(&tool)?;
        tool.asset = asset("T-02", 2);
        tool.partner = Some(Link::new(first as u128));
        tool.inspections = vec![Reading {
            station: location(1),
            level: 9,
            passed: true,
        }]
        .into();
        let second = w.insert(&tool)?;
        let cabinet = w.insert(&Cabinet {
            asset: asset("C-01", 1),
            contents: vec![Link::new(first as u128), Link::new(second as u128)].into(),
        })?;
        w.insert(&Loan {
            equipment: Link::new(second as u128),
            comment: "夜班借用".into(),
        })?;
        let owner = w.insert(&Technician {
            name: Token::new("Alex").unwrap(),
        })?;
        w.insert(&Technician {
            name: Token::new("Jo").unwrap(),
        })?;
        // One forward field, three useful queries: all assets, tools only,
        // or cabinets only. The second technician has no incoming links.
        for id in [first, second, cabinet] {
            let mut item = w.get(id)?;
            item["data"]["asset"]["owner"] = owner.to_string().into();
            w.replace_data(id, item["type"].as_str().unwrap(), &item["data"])?;
        }
        Ok(())
    })
}
