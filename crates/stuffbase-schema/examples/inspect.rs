use stuffbase_schema::*;

named_scalar!(pub Badge: Token);
fields! {
    pub static MODEL;
    Credit: Value { name: Badge }
    Work: Abstract { title: Option<Text> }
    Note: Entity {
        work: Parent<Work>,
        authors: List<Credit>,
        reply_to: Option<Link<Note>>,
    }
}

fn main() -> Result<(), String> {
    MODEL.check()?;
    let root = std::env::args().nth(1).unwrap_or_else(|| "Note".into());
    MODEL.walk(&root, |path, field| println!("{path:<38} {}", field.shape))?;
    #[cfg(feature = "serde")]
    println!("{}", MODEL.descriptor());
    Ok(())
}
