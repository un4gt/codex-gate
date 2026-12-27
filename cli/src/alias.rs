use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::adapters::{all_adapters, find_adapter};
use crate::error::{CliError, CliResult};
use crate::runner::{FARO_SHIM_MARKER, is_faro_shim};

pub fn resolve_shim_dir() -> CliResult<PathBuf> {
    if let Ok(override_dir) = std::env::var("FARO_SHIM_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    #[cfg(windows)]
    {
        let base = dirs::data_local_dir()
            .ok_or_else(|| CliError::new("unable to locate local app data directory for shims"))?;
        Ok(base.join("faro").join("shims"))
    }
    #[cfg(not(windows))]
    {
        let home = dirs::home_dir()
            .ok_or_else(|| CliError::new("unable to locate user home directory"))?;
        Ok(home.join(".local").join("bin"))
    }
}

fn current_faro_exe() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "faro".to_string())
}

fn shim_filename(exe_name: &str) -> String {
    #[cfg(windows)]
    {
        format!("{exe_name}.cmd")
    }
    #[cfg(not(windows))]
    {
        exe_name.to_string()
    }
}

fn render_shim_script(faro_exe: &str, adapter_id: &str) -> String {
    #[cfg(windows)]
    {
        format!(
            "@echo off\r\nREM {FARO_SHIM_MARKER} {adapter_id}\r\n\"{faro_exe}\" {adapter_id} %*\r\n"
        )
    }
    #[cfg(not(windows))]
    {
        let escaped = faro_exe.replace('"', "\\\"");
        format!(
            "#!/usr/bin/env sh\n# {FARO_SHIM_MARKER} {adapter_id}\nexec \"{escaped}\" {adapter_id} \"$@\"\n"
        )
    }
}

fn set_executable_permissions(path: &Path) -> CliResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn extract_shim_adapter_id(path: &Path) -> Option<String> {
    if !is_faro_shim(path) {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    for line in raw.lines() {
        if let Some((_, rest)) = line.split_once(FARO_SHIM_MARKER) {
            let id = rest.trim();
            if !id.is_empty() {
                return Some(id.to_string());
            }
        }
    }
    None
}

fn is_dir_on_path(dir: &Path) -> bool {
    let Ok(path_var) = std::env::var("PATH") else {
        return false;
    };
    let canonical_target = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    std::env::split_paths(&path_var).any(|entry| {
        let canonical_entry = fs::canonicalize(&entry).unwrap_or(entry);
        #[cfg(windows)]
        {
            canonical_entry
                .to_string_lossy()
                .eq_ignore_ascii_case(&canonical_target.to_string_lossy())
        }
        #[cfg(not(windows))]
        {
            canonical_entry == canonical_target
        }
    })
}

pub fn install_shims_in(
    dir: &Path,
    faro_exe: &str,
    agents: &[String],
    all: bool,
    force: bool,
) -> CliResult<Vec<(String, PathBuf)>> {
    let adapters = if all {
        all_adapters()
    } else {
        if agents.is_empty() {
            let names: Vec<&str> = all_adapters().into_iter().map(|a| a.id()).collect();
            return Err(CliError::new(format!(
                "specify one or more agents (e.g. `faro alias install claude codex`) or pass `--all`. Available: {}",
                names.join(", ")
            )));
        }
        let mut seen = BTreeSet::new();
        let mut selected = Vec::new();
        for name in agents {
            let adapter = find_adapter(name).ok_or_else(|| {
                CliError::new(format!(
                    "unknown agent '{name}'. Run `faro doctor` to see supported agents."
                ))
            })?;
            if seen.insert(adapter.id()) {
                selected.push(adapter);
            }
        }
        selected
    };

    fs::create_dir_all(dir)?;
    let mut installed = Vec::new();
    for adapter in adapters {
        let exe_name = adapter.executables()[0];
        let shim_path = dir.join(shim_filename(exe_name));
        if shim_path.exists() && !is_faro_shim(&shim_path) && !force {
            return Err(CliError::new(format!(
                "refusing to overwrite non-Faro file at {}. Re-run with `--force` if you want to replace it.",
                shim_path.display()
            )));
        }
        let script = render_shim_script(faro_exe, adapter.id());
        fs::write(&shim_path, script.as_bytes())?;
        set_executable_permissions(&shim_path)?;
        installed.push((adapter.id().to_string(), shim_path));
    }
    Ok(installed)
}

pub fn remove_shims_in(
    dir: &Path,
    agents: &[String],
    all: bool,
) -> CliResult<Vec<(String, PathBuf)>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut removed = Vec::new();

    if all {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if let Some(id) = extract_shim_adapter_id(&path) {
                fs::remove_file(&path)?;
                removed.push((id, path));
            }
        }
        removed.sort_by(|a, b| a.0.cmp(&b.0));
        return Ok(removed);
    }

    if agents.is_empty() {
        return Err(CliError::new(
            "specify one or more agents to remove (e.g. `faro alias remove claude`) or pass `--all`.",
        ));
    }

    let mut seen = BTreeSet::new();
    for name in agents {
        let adapter =
            find_adapter(name).ok_or_else(|| CliError::new(format!("unknown agent '{name}'")))?;
        if !seen.insert(adapter.id()) {
            continue;
        }
        let shim_path = dir.join(shim_filename(adapter.executables()[0]));
        if !shim_path.exists() {
            continue;
        }
        if !is_faro_shim(&shim_path) {
            return Err(CliError::new(format!(
                "refusing to delete non-Faro file at {}.",
                shim_path.display()
            )));
        }
        fs::remove_file(&shim_path)?;
        removed.push((adapter.id().to_string(), shim_path));
    }
    Ok(removed)
}

pub fn list_shims_in(dir: &Path) -> CliResult<Vec<(String, PathBuf)>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if let Some(id) = extract_shim_adapter_id(&path) {
            found.push((id, path));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

pub fn run_alias_install(agents: &[String], all: bool, force: bool) -> CliResult<()> {
    let dir = resolve_shim_dir()?;
    let faro_exe = current_faro_exe();
    let installed = install_shims_in(&dir, &faro_exe, agents, all, force)?;
    println!(
        "Installed {} Faro alias shim(s) in {}:",
        installed.len(),
        dir.display()
    );
    for (id, path) in &installed {
        println!("  {:<14} -> {}", id, path.display());
    }
    if !is_dir_on_path(&dir) {
        println!();
        println!("Note: {} is not currently on your PATH.", dir.display());
        #[cfg(windows)]
        {
            println!(
                "Prepend it in PowerShell so shims take precedence:\n  $env:PATH = \"{};$env:PATH\"",
                dir.display()
            );
        }
        #[cfg(not(windows))]
        {
            println!(
                "Prepend it in your shell profile so shims take precedence:\n  export PATH=\"{}:$PATH\"",
                dir.display()
            );
        }
    }
    Ok(())
}

pub fn run_alias_remove(agents: &[String], all: bool) -> CliResult<()> {
    let dir = resolve_shim_dir()?;
    let removed = remove_shims_in(&dir, agents, all)?;
    if removed.is_empty() {
        println!("No matching Faro alias shims found in {}.", dir.display());
        return Ok(());
    }
    println!("Removed {} Faro alias shim(s):", removed.len());
    for (id, path) in &removed {
        println!("  {:<14} ({})", id, path.display());
    }
    Ok(())
}

pub fn run_alias_list() -> CliResult<()> {
    let dir = resolve_shim_dir()?;
    let shims = list_shims_in(&dir)?;
    println!("Shim directory: {}", dir.display());
    if shims.is_empty() {
        println!("No Faro alias shims installed.");
        return Ok(());
    }
    for (id, path) in shims {
        println!("  {:<14} -> {}", id, path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_list_and_remove_shims_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let installed = install_shims_in(
            dir.path(),
            "/usr/local/bin/faro",
            &["claude".to_string(), "prime".to_string()],
            false,
            false,
        )
        .unwrap();
        assert_eq!(installed.len(), 2);
        assert!(is_faro_shim(&installed[0].1));
        assert!(is_faro_shim(&installed[1].1));

        let listed = list_shims_in(dir.path()).unwrap();
        let ids: Vec<&str> = listed.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["claude", "prime-agent"]);

        let removed = remove_shims_in(dir.path(), &[], true).unwrap();
        assert_eq!(removed.len(), 2);
        assert!(list_shims_in(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn refuses_to_overwrite_or_delete_non_faro_file() {
        let dir = tempfile::tempdir().unwrap();
        let foreign = dir.path().join(shim_filename("claude"));
        fs::write(&foreign, b"#!/bin/sh\necho real-claude\n").unwrap();
        assert!(!is_faro_shim(&foreign));

        let err = install_shims_in(
            dir.path(),
            "/usr/local/bin/faro",
            &["claude".to_string()],
            false,
            false,
        )
        .unwrap_err();
        assert!(err.message.contains("refusing to overwrite non-Faro file"));

        let del_err = remove_shims_in(dir.path(), &["claude".to_string()], false).unwrap_err();
        assert!(del_err.message.contains("refusing to delete non-Faro file"));
        assert!(foreign.exists());
    }
}
