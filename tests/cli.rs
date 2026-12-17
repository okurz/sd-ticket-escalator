use std::fs;
use std::process::Command;

use tempfile::tempdir;

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_sd-ticket-escalator"))
}

#[test]
fn prints_version() {
    let output = binary()
        .arg("--version")
        .output()
        .expect("binary should run");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("sd-ticket-escalator {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn audit_defaults_to_dry_run() {
    let output = binary().arg("audit").output().expect("binary should run");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "audit: not implemented yet (dry-run: true)\n"
    );
}

#[test]
fn run_live_flag_disables_dry_run() {
    let output = binary()
        .args(["run", "--live"])
        .output()
        .expect("binary should run");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "run: not implemented yet (dry-run: false)\n"
    );
}

#[test]
fn config_can_enable_live_and_dry_run_flag_overrides_it() {
    let dir = tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    fs::write(&config_path, "[escalation]\nlive = true\n").unwrap();

    let live_output = binary()
        .args(["run", "--config"])
        .arg(&config_path)
        .output()
        .expect("binary should run");
    assert!(live_output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&live_output.stdout),
        "run: not implemented yet (dry-run: false)\n"
    );

    let dry_output = binary()
        .args(["run", "--dry-run", "--config"])
        .arg(&config_path)
        .output()
        .expect("binary should run");
    assert!(dry_output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&dry_output.stdout),
        "run: not implemented yet (dry-run: true)\n"
    );
}

#[test]
fn invalid_config_fails_with_parse_error() {
    let dir = tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    fs::write(&config_path, "[service_desk]\nunknown_field = true\n").unwrap();
    let output = binary()
        .args(["audit", "--config"])
        .arg(&config_path)
        .output()
        .expect("binary should run");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown field"));
}

#[test]
fn missing_explicit_config_fails() {
    let dir = tempdir().unwrap();
    let config_path = dir.path().join("missing.toml");
    let output = binary()
        .args(["audit", "--config"])
        .arg(&config_path)
        .output()
        .expect("binary should run");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("reading config"));
}
