use std::process::Command;

#[test]
fn version_flag_prints_the_binary_name_and_crate_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_proofs"))
        .arg("--version")
        .output()
        .expect("run the proofs binary");

    assert!(output.status.success(), "exit status: {}", output.status);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("proofs {}\n", env!("CARGO_PKG_VERSION"))
    );
}
