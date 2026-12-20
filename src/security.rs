use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

pub fn check_sensitive_file_permissions(path: &Path) -> Result<()> {
    let metadata =
        fs::metadata(path).with_context(|| format!("reading metadata for {}", path.display()))?;
    if !metadata.is_file() {
        bail!("sensitive path {} is not a regular file", path.display());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o007 != 0 || mode & 0o020 != 0 || mode & 0o400 == 0 {
            bail!(
                "sensitive file {} has insecure mode {:04o}; expected 0600 (or group-readable 0440 for container mounts)",
                path.display(),
                mode
            );
        }
    }
    Ok(())
}

pub fn read_secret_file(path: &Path, label: &str) -> Result<String> {
    check_sensitive_file_permissions(path)?;
    let content =
        fs::read_to_string(path).with_context(|| format!("reading {label} {}", path.display()))?;
    let value = content.trim();
    if value.is_empty() {
        bail!("{label} {} is empty", path.display());
    }
    Ok(value.to_owned())
}

pub fn validate_http_url(raw: &str, allow_insecure_http: bool) -> Result<String> {
    let url = raw.trim();
    if url.is_empty() {
        bail!("URL is empty");
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("URL contains whitespace or control characters");
    }
    if url.contains('#') {
        bail!("URL must not contain a fragment: {}", redact_url(url));
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        bail!(
            "URL must use https:// (or http:// with allow_insecure_http): {}",
            redact_url(url)
        );
    };
    if rest.is_empty() {
        bail!("URL has no host: {}", redact_url(url));
    }
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        bail!(
            "URL must include a host without credentials: {}",
            redact_url(url)
        );
    }
    match scheme {
        "https" => {}
        "http" if allow_insecure_http => {}
        "http" => {
            bail!(
                "URL must use https:// (set allow_insecure_http = true explicitly for local testing): {}",
                redact_url(url)
            )
        }
        _ => bail!(
            "URL must use https:// (or explicitly allowed http://): {}",
            redact_url(url)
        ),
    }
    Ok(url.to_owned())
}

pub fn redact_url(raw: &str) -> String {
    let Some((scheme, rest)) = raw.split_once("://") else {
        return "<redacted-url>".to_owned();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let host = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    if host.is_empty() {
        return "<redacted-url>".to_owned();
    }
    if authority_end < rest.len() {
        format!("{scheme}://{host}/<redacted>")
    } else {
        format!("{scheme}://{host}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

    #[cfg(unix)]
    fn write_with_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        let mut file = fs::File::create(path).unwrap();
        file.write_all(b"secret\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn sensitive_file_permissions_reject_world_or_group_write() {
        let dir = tempdir().unwrap();
        for (mode, expected_ok) in [
            (0o600, true),
            (0o400, true),
            (0o440, true),
            (0o640, true),
            (0o644, false),
            (0o660, false),
            (0o604, false),
        ] {
            let path = dir.path().join(format!("secret-{mode:o}"));
            write_with_mode(&path, mode);
            assert_eq!(
                check_sensitive_file_permissions(&path).is_ok(),
                expected_ok,
                "mode {mode:o}"
            );
        }
    }

    #[test]
    fn read_secret_file_trims_and_rejects_empty() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("secret");
        fs::write(&path, " value \n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(read_secret_file(&path, "token").unwrap(), "value");
        let empty = dir.path().join("empty");
        fs::write(&empty, " \n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&empty, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(read_secret_file(&empty, "token").is_err());
    }

    #[test]
    fn url_validation_requires_https_unless_explicitly_allowed() {
        assert_eq!(
            validate_http_url(" https://sd.example/path ", false).unwrap(),
            "https://sd.example/path"
        );
        assert!(validate_http_url("http://sd.example", false).is_err());
        assert_eq!(
            validate_http_url("http://127.0.0.1:8080", true).unwrap(),
            "http://127.0.0.1:8080"
        );
        assert!(validate_http_url("ftp://sd.example", true).is_err());
        assert!(validate_http_url("https://user:pass@sd.example", false).is_err());
        assert!(validate_http_url("https://sd.example/#frag", false).is_err());
        assert!(validate_http_url("https://", false).is_err());
    }

    #[test]
    fn redacts_paths_queries_and_userinfo() {
        assert_eq!(
            redact_url("https://hooks.example/services/secret"),
            "https://hooks.example/<redacted>"
        );
        assert_eq!(
            redact_url("https://user:pass@hooks.example?x=1"),
            "https://hooks.example/<redacted>"
        );
        assert_eq!(redact_url("https://hooks.example"), "https://hooks.example");
        assert_eq!(redact_url("not a url"), "<redacted-url>");
    }
}
