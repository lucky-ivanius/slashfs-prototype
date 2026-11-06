use std::process::Command;

#[test]
fn version_flag_prints_the_binary_name_and_crate_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_slashfs"))
        .arg("--version")
        .output()
        .expect("run the slashfs binary");

    assert!(output.status.success(), "exit status: {}", output.status);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("slashfs {}\n", env!("CARGO_PKG_VERSION"))
    );
}
