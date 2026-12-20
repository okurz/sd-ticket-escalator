use std::fs;
use std::process::Command;

use tempfile::tempdir;

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_sd-ticket-escalator"))
}

fn write_private(path: &std::path::Path, content: &str) {
    fs::write(path, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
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
fn help_lists_commands_and_mode_flags() {
    let output = binary().arg("--help").output().expect("binary should run");
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("audit"));
    assert!(text.contains("run"));
    assert!(text.contains("digest"));
    assert!(text.contains("process-update"));
    assert!(text.contains("check"));
    assert!(text.contains("--live"));
    assert!(text.contains("--dry-run"));
}

#[test]
fn live_and_dry_run_flags_conflict() {
    let output = binary()
        .args(["run", "--live", "--dry-run"])
        .output()
        .expect("binary should run");
    assert!(!output.status.success());
}

#[test]
fn invalid_config_fails_with_parse_error() {
    let dir = tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    write_private(&config_path, "[service_desk]\nunknown_field = true\n");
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

#[test]
fn missing_token_fails_before_network() {
    let dir = tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    let token_path = dir.path().join("missing-token");
    write_private(
        &config_path,
        &format!(
            "[service_desk]\nbase_url = \"https://example.invalid\"\ntoken_file = \"{}\"\n",
            token_path.display()
        ),
    );
    let output = binary()
        .args(["audit", "--config"])
        .arg(&config_path)
        .output()
        .expect("binary should run");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("reading token file"));
}

#[test]
fn config_path_can_come_from_environment() {
    let dir = tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    write_private(&config_path, "[service_desk]\nunknown_field = true\n");
    let output = binary()
        .arg("audit")
        .env("SD_TICKET_ESCALATOR_CONFIG", &config_path)
        .output()
        .expect("binary should run");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown field"));
}

#[test]
fn check_command_validates_offline_configuration() {
    let dir = tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    let token_path = dir.path().join("token");
    let state_path = dir.path().join("state.json");
    write_private(&token_path, "token-value\n");
    write_private(
        &config_path,
        &format!(
            "[service_desk]\nbase_url = \"https://example.invalid\"\ntoken_file = \"{}\"\n[runtime]\nstate_file = \"{}\"\n",
            token_path.display(),
            state_path.display()
        ),
    );
    let output = binary()
        .args(["check", "--config"])
        .arg(&config_path)
        .output()
        .expect("binary should run");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("configuration valid"));
    assert!(stdout.contains("not created yet"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("summary: check=ok"));
}
