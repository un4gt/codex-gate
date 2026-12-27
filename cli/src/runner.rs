use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Once;

use crate::config::{mask_secret, restrict_dir_permissions, write_restricted_file};
use crate::error::{CliError, CliResult};

static CTRLC_INSTALLED: Once = Once::new();

/// RAII temporary workspace with user-only permissions (0700 on Unix) that deletes
/// all ephemeral session settings files when dropped.
pub struct EphemeralDir {
    path: PathBuf,
}

impl EphemeralDir {
    pub fn create(prefix: &str) -> CliResult<Self> {
        let mut rand_bytes = [0u8; 8];
        getrandom::fill(&mut rand_bytes)
            .map_err(|err| CliError::new(format!("OS randomness error: {err}")))?;
        let suffix: String = rand_bytes.iter().map(|b| format!("{b:02x}")).collect();
        let dir =
            std::env::temp_dir().join(format!("faro-{prefix}-{}-{suffix}", std::process::id()));
        fs::create_dir_all(&dir)?;
        restrict_dir_permissions(&dir);
        Ok(Self { path: dir })
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn write_secret_file(&self, name: &str, contents: &[u8]) -> CliResult<PathBuf> {
        let file = self.path.join(name);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
            restrict_dir_permissions(parent);
        }
        write_restricted_file(&file, contents)?;
        Ok(file)
    }
}

impl Drop for EphemeralDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Clone, Debug)]
pub struct EphemeralFilePreview {
    pub path: PathBuf,
    pub content: String,
}

#[derive(Clone, Debug)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env_set: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    pub generated_files: Vec<EphemeralFilePreview>,
}

impl LaunchPlan {
    pub fn print_dry_run(&self, secret_to_redact: &str) {
        let redacted = mask_secret(secret_to_redact);
        let sanitize = |s: &str| {
            if secret_to_redact.is_empty() {
                s.to_string()
            } else {
                s.replace(secret_to_redact, &redacted)
            }
        };

        println!("Program: {}", self.program.display());
        if !self.args.is_empty() {
            println!("Args:");
            for arg in &self.args {
                println!("  {}", sanitize(arg));
            }
        }
        if !self.env_set.is_empty() {
            println!("Env set:");
            for (key, value) in &self.env_set {
                println!("  {key}={}", sanitize(value));
            }
        }
        if !self.env_remove.is_empty() {
            println!("Env unset: {}", self.env_remove.join(", "));
        }
        if !self.generated_files.is_empty() {
            println!("Ephemeral files (cleaned up on exit):");
            for file in &self.generated_files {
                println!("  --- {} ---", file.path.display());
                println!("{}", sanitize(&file.content));
            }
        }
    }

    pub fn execute(&self) -> CliResult<i32> {
        // Ignore Ctrl+C in the parent wrapper so interactive TUIs receive SIGINT directly
        // while `faro` stays alive to wait for child exit and clean up EphemeralDir.
        CTRLC_INSTALLED.call_once(|| {
            let _ = ctrlc::set_handler(|| {});
        });

        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        for key in &self.env_remove {
            cmd.env_remove(key);
        }
        for (key, value) in &self.env_set {
            cmd.env(key, value);
        }

        let mut child = cmd.spawn().map_err(|err| {
            CliError::new(format!(
                "failed to launch '{}': {err}",
                self.program.display()
            ))
        })?;

        let status = child.wait().map_err(|err| {
            CliError::new(format!(
                "failed while waiting for '{}': {err}",
                self.program.display()
            ))
        })?;
        Ok(status.code().unwrap_or(1))
    }
}

pub const FARO_SHIM_MARKER: &str = "faro-alias-shim:";

/// Returns true if `path` is a lightweight wrapper script created by `faro alias install`.
/// Skipping shims during executable discovery prevents recursive `shim -> faro -> shim` loops
/// when the shim directory precedes real binaries on `PATH`.
pub fn is_faro_shim(path: &std::path::Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() > 4096 {
        return false;
    }
    let Ok(raw) = fs::read(path) else {
        return false;
    };
    let text = String::from_utf8_lossy(&raw);
    text.contains(FARO_SHIM_MARKER)
}

pub fn find_executable_optional(candidates: &[&str]) -> Option<PathBuf> {
    for name in candidates {
        if let Ok(paths) = which::which_all(name) {
            for path in paths {
                if !is_faro_shim(&path) {
                    return Some(path);
                }
            }
        }
    }
    None
}

pub fn find_executable(candidates: &[&str], friendly_name: &str) -> CliResult<PathBuf> {
    if let Some(path) = find_executable_optional(candidates) {
        return Ok(path);
    }
    Err(CliError::new(format!(
        "could not find {friendly_name} executable ({}) on PATH. Install it first, or run `faro doctor`.",
        candidates.join(" / ")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_faro_alias_shims_and_ignores_regular_scripts() {
        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("claude");
        let real = dir.path().join("real-claude");
        fs::write(
            &shim,
            format!("#!/bin/sh\n# {FARO_SHIM_MARKER} claude\nexec faro claude \"$@\"\n"),
        )
        .unwrap();
        fs::write(&real, "#!/bin/sh\necho real\n").unwrap();

        assert!(is_faro_shim(&shim));
        assert!(!is_faro_shim(&real));
    }
}
