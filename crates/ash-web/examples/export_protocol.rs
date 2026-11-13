fn main() -> std::io::Result<()> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::write(
        root.join("web/src/protocol.ts"),
        ash_web::export_protocol_types(),
    )?;
    let status = std::process::Command::new(if cfg!(windows) { "npm.cmd" } else { "npm" })
        .args(["exec", "--", "vp", "fmt", "src/protocol.ts"])
        .current_dir(root.join("web"))
        .status()?;
    if !status.success() {
        return Err(std::io::Error::other("protocol formatting failed"));
    }
    Ok(())
}
