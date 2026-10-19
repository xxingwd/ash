fn main() -> std::io::Result<()> {
    let web = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web");
    std::fs::write(
        web.join("src/protocol.ts"),
        ash_web::export_protocol_types(),
    )?;
    let status = std::process::Command::new(if cfg!(windows) { "npm.cmd" } else { "npm" })
        .args(["exec", "--", "prettier", "--write", "src/protocol.ts"])
        .current_dir(web)
        .status()?;
    if !status.success() {
        return Err(std::io::Error::other("protocol formatting failed"));
    }
    Ok(())
}
