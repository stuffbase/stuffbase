//! Run with `cargo run --example hello`. Everything lives in memory.
use stuffbase::prelude::*;

fields! {
    pub static THINGS;
    Thing: Entity { name: Text, price: UInt }
}

fn main() -> anyhow::Result<()> {
    let mut db = Database::memory(&THINGS)?;
    for (name, price) in [("Pencil", 2), ("Notebook", 8), ("Lamp", 25)] {
        db.insert(&Thing {
            name: name.into(),
            price,
        })?;
    }
    let result = db.request(
        "POST",
        "/api/query",
        br#"{
        "class":"Thing",
        "filters":[{"field":"Thing.price","op":"lte","value":"10"}],
        "sort":[{"field":"Thing.price","dir":"desc"}]
    }"#,
    )?;
    for item in result["items"].as_array().unwrap() {
        println!(
            "{}: {}",
            item["data"]["name"].as_str().unwrap(),
            item["data"]["price"]
        );
    }
    Ok(())
}
