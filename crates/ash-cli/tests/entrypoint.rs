use std::process::Command;

#[test]
fn no_subcommand_prints_root_help_without_loading_data_directory() {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("not-a-directory");
    std::fs::write(&data, "fixture").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_ash"))
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("NO_COLOR", "1")
        .arg("--data-dir")
        .arg(&data)
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("Usage: ash [OPTIONS] [COMMAND]"), "{help}");
}
