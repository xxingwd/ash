use std::{env, error::Error};

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-env-changed=ASH_BUILD_COMMIT");
    let version = env::var("CARGO_PKG_VERSION")?;
    let commit = env::var("ASH_BUILD_COMMIT").unwrap_or_default();
    let identity = if commit.is_empty() {
        "dev".to_owned()
    } else {
        format!("main {commit}")
    };
    println!("cargo:rustc-env=CLI_BUILD_VERSION={version} ({identity})");
    Ok(())
}
