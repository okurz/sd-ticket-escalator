use std::process::Command;

#[test]
fn prints_name_and_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_sd-ticket-escalator"))
        .output()
        .expect("binary should run");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("sd-ticket-escalator {}\n", env!("CARGO_PKG_VERSION"))
    );
}
