use std::fs;
use std::path::Path;

fn asset(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("reading {}: {error}", path.display()))
}

#[test]
fn containerfile_builds_release_binary_and_runs_non_root() {
    let containerfile = asset("Containerfile");
    assert!(containerfile.contains("cargo build --locked --release"));
    assert!(containerfile.contains("find src -type f -exec touch {} +"));
    assert!(containerfile.contains("COPY --from=builder /src/target/release/sd-ticket-escalator"));
    assert!(containerfile.contains("USER 65532:65532"));
}

#[test]
fn container_workflow_publishes_short_commit_image() {
    let workflow = asset(".github/workflows/container.yml");
    assert!(workflow.contains("packages: write"));
    assert!(workflow.contains("secrets.GHCR_PUSH_TOKEN"));
    assert!(workflow.contains("branches: [main]"));
    assert!(workflow.contains("paths:"));
    assert!(workflow.contains("tag=sha-${GITHUB_SHA:0:7}"));
    assert!(workflow.contains("ghcr.io/okurz/sd-ticket-escalator:${{ env.tag }}"));
    assert!(workflow.contains("docker/setup-buildx-action@"));
    assert!(workflow.contains("docker/login-action@"));
    assert!(workflow.contains("docker/build-push-action@"));
    assert!(workflow.contains("cache-from: type=gha"));
    assert!(workflow.contains("cache-to: type=gha,mode=max"));
}

#[test]
fn kubernetes_config_keeps_dry_run_and_container_paths() {
    let configmap = asset("contrib/kubernetes/configmap.yaml");
    assert!(configmap.contains("live = false"));
    assert!(configmap.contains("token_file = \"/etc/sd-ticket-escalator/token\""));
    assert!(configmap.contains("state_file = \"/var/lib/sd-ticket-escalator/state.json\""));
    assert!(configmap.contains("timezone = \"Europe/Berlin\""));
    assert!(configmap.contains("quiet_periods = [\"12-18..01-07\"]"));
}

#[test]
fn kubernetes_cronjobs_use_schedules_timezone_and_forbid_concurrency() {
    let cronjobs = asset("contrib/kubernetes/cronjobs.yaml");
    assert_eq!(cronjobs.matches("kind: CronJob").count(), 2);
    assert!(cronjobs.contains("name: sd-ticket-escalator-run"));
    assert!(cronjobs.contains("name: sd-ticket-escalator-digest"));
    assert!(cronjobs.contains("schedule: \"0 7 * * *\""));
    assert!(cronjobs.contains("schedule: \"0 8 * * 1\""));
    assert!(cronjobs.contains("timeZone: Europe/Berlin"));
    assert_eq!(cronjobs.matches("concurrencyPolicy: Forbid").count(), 2);
    assert!(cronjobs.contains("- /etc/sd-ticket-escalator/config.toml"));
    assert!(cronjobs.contains("run"));
    assert!(cronjobs.contains("digest"));
    assert!(cronjobs.contains("claimName: sd-ticket-escalator-state"));
    assert!(cronjobs.contains("name: sd-ticket-escalator-secrets"));
    assert!(cronjobs.contains("name: sd-ticket-escalator-config"));
    assert!(cronjobs.contains("name: sd-ticket-escalator-slack-webhook"));
    assert!(cronjobs.contains("path: slack_webhook_url"));
    assert!(cronjobs.contains("optional: true"));
}

#[test]
fn kubernetes_pvc_and_secret_template_are_safe_defaults() {
    let pvc = asset("contrib/kubernetes/pvc.yaml");
    assert!(pvc.contains("storageClassName: REPLACE_ME"));
    assert!(pvc.contains("storage: 100Mi"));
    assert!(pvc.contains("ReadWriteOnce"));
    let secret = asset("contrib/kubernetes/secret-template.yaml");
    assert!(secret.contains("token: REPLACE_ME"));
    assert!(!secret.contains("token: REPLACE_ME\n  token:"));
    let slack_secret = asset("contrib/kubernetes/slack-webhook-secret-template.yaml");
    assert!(slack_secret.contains("name: sd-ticket-escalator-slack-webhook"));
    assert!(slack_secret.contains("webhook_url: REPLACE_ME"));
}

#[test]
fn kubernetes_kustomization_applies_only_runtime_resources() {
    let kustomization = asset("contrib/kubernetes/kustomization.yaml");
    assert!(kustomization.contains("- configmap.yaml"));
    assert!(kustomization.contains("- pvc.yaml"));
    assert!(kustomization.contains("- cronjobs.yaml"));
    assert!(!kustomization.contains("secret-template.yaml"));
    assert!(!kustomization.contains("slack-webhook-secret-template.yaml"));
    assert!(!kustomization.contains("kind: Namespace"));
    assert!(kustomization.contains("newTag: sha-REPLACE_ME"));
}

#[test]
fn deployment_documentation_covers_rancher_rollout_and_rollback() {
    let documentation = asset("doc/deployment.md");
    assert!(documentation.contains("contrib/kubernetes"));
    assert!(documentation.contains("--kubeconfig"));
    assert!(documentation.contains("sd-ticket-escalator-secrets"));
    assert!(documentation.contains("sd-ticket-escalator-slack-webhook"));
    assert!(documentation.contains("webhook_url_file"));
    assert!(documentation.contains("ghcr.io/okurz/sd-ticket-escalator"));
    assert!(documentation.contains("kubectl"));
    assert!(documentation.contains("rollback") || documentation.contains("Rollback"));
}

#[test]
fn example_and_kubernetes_configs_parse_and_validate() {
    use sd_ticket_escalator::config::Config;
    let example: Config = toml::from_str(&asset("config.example.toml")).unwrap();
    example.validate().unwrap();
    assert!(!example.escalation.live);
    assert!(!example.service_desk.allow_insecure_http);
    let configmap = asset("contrib/kubernetes/configmap.yaml");
    let mut lines = configmap.lines();
    let mut config_text = String::new();
    let mut in_config = false;
    for line in lines.by_ref() {
        if line.trim() == "config.toml: |" {
            in_config = true;
            continue;
        }
        if in_config {
            let Some(stripped) = line.strip_prefix("    ") else {
                break;
            };
            config_text.push_str(stripped);
            config_text.push('\n');
        }
    }
    assert!(!config_text.is_empty());
    let kube: Config = toml::from_str(&config_text).unwrap();
    kube.validate().unwrap();
    assert!(!kube.escalation.live);
    assert_eq!(kube.service_desk.service_desk_id, 1);
    assert_eq!(kube.runtime.retention_days, 90);
}

#[test]
fn contributor_files_and_ci_makefile_gate_exist() {
    for path in [
        "CONTRIBUTING.md",
        "SECURITY.md",
        ".github/PULL_REQUEST_TEMPLATE.md",
        ".github/ISSUE_TEMPLATE/bug_report.md",
        ".github/ISSUE_TEMPLATE/feature_request.md",
    ] {
        assert!(!asset(path).trim().is_empty(), "missing {path}");
    }
    let workflow = asset(".github/workflows/ci.yml");
    for target in [
        "make check-fmt",
        "make check-clippy",
        "make check-lock",
        "make check-doc",
        "make test-unit",
        "make check-msrv",
        "make check-static",
        "make coverage",
    ] {
        assert!(workflow.contains(target), "CI missing {target}");
    }
}
