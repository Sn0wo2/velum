fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("Velum"))?;
    }
    println!("cargo:rerun-if-changed=build.rs");
    Ok(())
}
