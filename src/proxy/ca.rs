//! Local development CA helper writing metadata and generating/trusting a dev root cert
//! via existing system tools (`openssl` or Windows `New-SelfSignedCertificate` / `certutil`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::router::normalize_suffix;

const CA_COMMON_NAME: &str = "Tinbox Local Dev CA";

/// Status of the local development CA and HTTPS readiness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaStatus {
    pub ca_dir: String,
    pub cert_path: String,
    pub key_path: String,
    pub metadata_path: String,
    pub cert_exists: bool,
    pub key_exists: bool,
    pub trusted: bool,
    pub https_enabled: bool,
    pub generator: String,
    pub trust_command: String,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CaMetadata {
    domain_suffix: String,
    common_name: String,
    created_at_unix_ms: u64,
    generator: String,
    cert_path: String,
    key_path: String,
    trust_command: String,
    instructions: Vec<String>,
}

/// Returns `~/.tinbox/ca` (falling back to `<engine_root>/.cache/ca` if home env is unset).
#[must_use]
pub fn default_ca_dir(engine_root: &Path) -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    match home {
        Some(h) if !h.as_os_str().is_empty() => h.join(".tinbox").join("ca"),
        _ => engine_root.join(".cache").join("ca"),
    }
}

fn validate_suffix_safe(raw: &str) -> Result<String, String> {
    let suffix = normalize_suffix(raw);
    if !suffix
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
    {
        return Err(format!("Invalid domain suffix for CA: '{suffix}'"));
    }
    Ok(suffix)
}

fn trust_command_for(cert_path: &Path) -> String {
    format!("certutil -user -addstore Root \"{}\"", cert_path.display())
}

fn check_windows_cert_trusted() -> bool {
    if !cfg!(windows) {
        return false;
    }
    Command::new("certutil")
        .args(["-user", "-verifystore", "Root", CA_COMMON_NAME])
        .output()
        .is_ok_and(|out| out.status.success())
}

fn locate_existing_cert(ca_dir: &Path) -> (PathBuf, PathBuf) {
    let crt = ca_dir.join("ca.crt");
    let cer = ca_dir.join("ca.cer");
    let cert_path = if crt.is_file() {
        crt
    } else if cer.is_file() {
        cer
    } else {
        ca_dir.join("ca.crt")
    };
    let key_path = ca_dir.join("ca.key");
    (cert_path, key_path)
}

/// Inspects local CA directory state strictly read-only.
#[must_use]
pub fn ca_status(engine_root: &Path) -> CaStatus {
    let ca_dir = default_ca_dir(engine_root);
    let (cert_path, key_path) = locate_existing_cert(&ca_dir);
    let metadata_path = ca_dir.join("ca_info.json");
    let cert_exists = cert_path.is_file();
    let key_exists = key_path.is_file();
    let generator = fs::read_to_string(&metadata_path)
        .ok()
        .and_then(|t| serde_json::from_str::<CaMetadata>(&t).ok())
        .map_or_else(|| "none".to_owned(), |m| m.generator);
    let trusted = cert_exists && check_windows_cert_trusted();
    let trust_command = trust_command_for(&cert_path);
    let mut notes = Vec::new();
    if !cert_exists {
        notes.push("No local dev CA certificate found; run `tinbox proxy init-ca`.".to_owned());
    } else if !trusted {
        notes.push(format!(
            "Run `{trust_command}` to trust the dev CA for current user."
        ));
    }
    if cert_exists && !key_exists {
        notes.push(
            "Public certificate exists without ca.key (generated via Windows cert store). HTTPS server termination requires an exported key/PFX or OpenSSL CA."
                .to_owned(),
        );
    }
    CaStatus {
        ca_dir: ca_dir.display().to_string(),
        cert_path: cert_path.display().to_string(),
        key_path: key_path.display().to_string(),
        metadata_path: metadata_path.display().to_string(),
        cert_exists,
        key_exists,
        trusted,
        https_enabled: cert_exists && key_exists,
        generator,
        trust_command,
        notes,
    }
}

fn try_generate_with_openssl(ca_dir: &Path, suffix: &str) -> Option<(PathBuf, PathBuf)> {
    let key_path = ca_dir.join("ca.key");
    let cert_path = ca_dir.join("ca.crt");
    let subj = format!("/CN={CA_COMMON_NAME}/O=Tinbox ({suffix})");
    let output = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            &key_path.display().to_string(),
            "-out",
            &cert_path.display().to_string(),
            "-days",
            "825",
            "-subj",
            &subj,
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign,cRLSign",
        ])
        .output()
        .ok()?;
    if output.status.success() && cert_path.is_file() && key_path.is_file() {
        Some((cert_path, key_path))
    } else {
        None
    }
}

fn try_generate_with_powershell(ca_dir: &Path, suffix: &str) -> Result<PathBuf, String> {
    if !cfg!(windows) {
        return Err("PowerShell certificate generation is only available on Windows".to_owned());
    }
    let cert_path = ca_dir.join("ca.cer");
    let escaped_path = cert_path.display().to_string().replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference='Stop'; \
         $c=New-SelfSignedCertificate -Type Custom -Subject 'CN={CA_COMMON_NAME},O=Tinbox' \
         -DnsName '*.{suffix}','{suffix}' \
         -KeyUsage CertSign,CRLSign,DigitalSignature \
         -CertStoreLocation 'Cert:\\CurrentUser\\My' \
         -NotAfter (Get-Date).AddYears(2) \
         -TextExtension @('2.5.29.19={{critical}}{{text}}ca=1'); \
         Export-Certificate -Cert $c -FilePath '{escaped_path}' -Force | Out-Null"
    );
    let output = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .map_err(|e| format!("Failed invoking powershell: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(format!("New-SelfSignedCertificate failed: {stderr}"));
    }
    if cert_path.is_file() {
        Ok(cert_path)
    } else {
        Err("PowerShell completed but ca.cer was not written".to_owned())
    }
}

fn run_certutil_trust(cert_path: &Path) -> Result<String, String> {
    if !cfg!(windows) {
        return Err("certutil trust import is only supported on Windows".to_owned());
    }
    let output = Command::new("certutil")
        .args([
            "-user",
            "-addstore",
            "Root",
            &cert_path.display().to_string(),
        ])
        .output()
        .map_err(|e| format!("Failed invoking certutil: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if output.status.success() {
        Ok(stdout)
    } else {
        Err(format!("certutil failed: {stderr} {stdout}")
            .trim()
            .to_owned())
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Initializes `~/.tinbox/ca/` metadata and generates a real dev CA certificate via `openssl`
/// or Windows `New-SelfSignedCertificate` when available. Never fabricates fake crypto certs.
pub fn init_ca(engine_root: &Path, domain_suffix: &str, trust: bool) -> Result<CaStatus, String> {
    let suffix = validate_suffix_safe(domain_suffix)?;
    let ca_dir = default_ca_dir(engine_root);
    fs::create_dir_all(&ca_dir)
        .map_err(|e| format!("Failed to create CA dir '{}': {e}", ca_dir.display()))?;

    let mut notes = Vec::new();
    let (existing_cert, existing_key) = locate_existing_cert(&ca_dir);
    let (cert_path, key_path, generator) = if existing_cert.is_file() {
        notes.push("Reusing existing local CA certificate.".to_owned());
        (existing_cert, existing_key, "existing".to_owned())
    } else if let Some((crt, key)) = try_generate_with_openssl(&ca_dir, &suffix) {
        notes.push("Generated real self-signed CA with openssl.".to_owned());
        (crt, key, "openssl".to_owned())
    } else {
        match try_generate_with_powershell(&ca_dir, &suffix) {
            Ok(cer) => {
                notes.push(
                    "Generated real self-signed CA with Windows New-SelfSignedCertificate (private key stays in Cert:\\CurrentUser\\My)."
                        .to_owned(),
                );
                (
                    cer,
                    ca_dir.join("ca.key"),
                    "powershell-new-self-signed-certificate".to_owned(),
                )
            }
            Err(err) => {
                notes.push(format!("Automatic CA generation unavailable: {err}"));
                notes.push(
                    "Install OpenSSL or run PowerShell `New-SelfSignedCertificate` manually, then re-run `tinbox proxy init-ca`."
                        .to_owned(),
                );
                (
                    ca_dir.join("ca.crt"),
                    ca_dir.join("ca.key"),
                    "instructions-only".to_owned(),
                )
            }
        }
    };

    let trust_command = trust_command_for(&cert_path);
    let instructions = vec![
        format!("Trust for current user (no admin needed): {trust_command}"),
        format!("Configure wildcard DNS suffix: *.{suffix} -> 127.0.0.1 (via `tinbox proxy sync-hosts --apply`)"),
        "HTTP proxy works immediately without trusting a CA.".to_owned(),
    ];
    let metadata_path = ca_dir.join("ca_info.json");
    let meta = CaMetadata {
        domain_suffix: suffix,
        common_name: CA_COMMON_NAME.to_owned(),
        created_at_unix_ms: now_unix_ms(),
        generator: generator.clone(),
        cert_path: cert_path.display().to_string(),
        key_path: key_path.display().to_string(),
        trust_command: trust_command.clone(),
        instructions,
    };
    let meta_json = serde_json::to_string_pretty(&meta)
        .map_err(|e| format!("Failed serializing CA metadata: {e}"))?;
    fs::write(&metadata_path, meta_json)
        .map_err(|e| format!("Failed writing '{}': {e}", metadata_path.display()))?;

    let cert_exists = cert_path.is_file();
    let key_exists = key_path.is_file();
    if trust {
        if cert_exists {
            match run_certutil_trust(&cert_path) {
                Ok(_) => notes.push("Trusted CA in CurrentUser\\Root store.".to_owned()),
                Err(err) => return Err(err),
            }
        } else {
            return Err("Cannot --trust because no CA certificate file was generated".to_owned());
        }
    }
    let trusted = cert_exists && check_windows_cert_trusted();
    Ok(CaStatus {
        ca_dir: ca_dir.display().to_string(),
        cert_path: cert_path.display().to_string(),
        key_path: key_path.display().to_string(),
        metadata_path: metadata_path.display().to_string(),
        cert_exists,
        key_exists,
        trusted,
        https_enabled: cert_exists && key_exists,
        generator,
        trust_command,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_domain_suffix_for_ca() {
        assert_eq!(
            validate_suffix_safe(".Tinbox.Local.").unwrap(),
            "tinbox.local"
        );
        assert!(validate_suffix_safe("bad';rm -rf").is_err());
        assert!(validate_suffix_safe("tinbox local").is_err());
    }

    #[test]
    fn trust_command_uses_certutil_user_root() {
        let cmd = trust_command_for(Path::new(r"C:\Users\me\.tinbox\ca\ca.crt"));
        assert!(cmd.starts_with("certutil -user -addstore Root "));
        assert!(cmd.contains("ca.crt"));
    }
}
