use crate::config::{DEFAULT_HELPER_BIN, DEFAULT_SUDOERS_FILE};
use crate::error::{Result, ThermocapError};
use crate::smc::fan::is_root;
use std::env;
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const TARGET_DIR: &str = "/Library/PrivilegedHelperTools";

const LEGACY_BINS: &[&str] = &[
    "/Library/PrivilegedHelperTools/pifan-smc",
    "/usr/local/bin/pifan",
    "/usr/local/bin/pifan-smc",
    "/usr/local/bin/thermocap-smc",
];

const LEGACY_SUDOERS: &[&str] = &["/etc/sudoers.d/pifan-smc", "/etc/sudoers.d/pifan"];

fn chown_root_wheel(path: &Path) -> Result<()> {
    let c_path = CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| ThermocapError::Setup("Invalid path containing NUL byte".to_string()))?;
    let rc = unsafe { libc::chown(c_path.as_ptr(), 0, 0) };
    if rc != 0 {
        return Err(ThermocapError::Io(std::io::Error::last_os_error()));
    }
    Ok(())
}

/// Verify that `dir` and all its ancestors are owned by root (uid=0) and not group/world writable.
/// Prevents privilege escalation via binary replacement in a user-writable directory.
fn verify_secure_ancestors(dir: &Path) -> Result<()> {
    let mut current = dir.to_path_buf();
    loop {
        let meta = fs::metadata(&current).map_err(|e| {
            ThermocapError::Setup(format!("Failed to stat '{}': {e}", current.display()))
        })?;
        let uid = meta.uid();
        let mode = meta.mode() & 0o7777;
        if uid != 0 {
            return Err(ThermocapError::Setup(format!(
                "Security Error: '{}' is owned by uid={uid} (must be root uid=0).",
                current.display()
            )));
        }
        if (mode & 0o022) != 0 {
            return Err(ThermocapError::Setup(format!(
                "Security Error: '{}' has mode {mode:o} (group/world writable).",
                current.display()
            )));
        }
        if current == Path::new("/") {
            break;
        }
        match current.parent() {
            Some(p) => current = p.to_path_buf(),
            None => break,
        }
    }
    Ok(())
}

fn resolve_install_user() -> Result<String> {
    let candidate = env::var("SUDO_USER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| env::var("USER").ok().filter(|s| !s.trim().is_empty()))
        .ok_or_else(|| {
            ThermocapError::Setup("Could not determine target username (SUDO_USER/USER)".into())
        })?;

    let valid = !candidate.is_empty()
        && candidate.len() <= 64
        && candidate
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if !valid {
        return Err(ThermocapError::Setup(format!(
            "Refusing unsafe username for sudoers entry: '{candidate}'"
        )));
    }
    Ok(candidate)
}

pub fn run_setup() -> Result<()> {
    if !cfg!(target_os = "macos") {
        return Err(ThermocapError::Setup(
            "Native AppleSMC setup is for macOS only.".to_string(),
        ));
    }
    if !is_root() {
        return Err(ThermocapError::Setup(
            "Please run with sudo: sudo thcap setup".to_string(),
        ));
    }

    let install_user = resolve_install_user()?;
    let current_exe = env::current_exe().and_then(fs::canonicalize)?;
    let target_dir = Path::new(TARGET_DIR);
    let target_bin = Path::new(DEFAULT_HELPER_BIN);
    let sudoers_path = Path::new(DEFAULT_SUDOERS_FILE);

    println!(
        "[1/4] Verifying {} security & preparing {} (root:wheel, 0755)...",
        target_dir.display(),
        target_bin.display()
    );
    fs::create_dir_all(target_dir)?;
    chown_root_wheel(target_dir)?;
    fs::set_permissions(target_dir, fs::Permissions::from_mode(0o755))?;
    verify_secure_ancestors(target_dir)?;

    println!(
        "[2/4] Installing single-binary SMC helper from {}...",
        current_exe.display()
    );
    let pid = std::process::id();
    let tmp_bin = target_dir.join(format!(".thermocap-smc.{pid}.tmp"));
    let copy_res = (|| -> Result<()> {
        fs::copy(&current_exe, &tmp_bin)?;
        chown_root_wheel(&tmp_bin)?;
        fs::set_permissions(&tmp_bin, fs::Permissions::from_mode(0o755))?;
        fs::rename(&tmp_bin, target_bin)?;
        Ok(())
    })();
    if let Err(err) = copy_res {
        let _ = fs::remove_file(&tmp_bin);
        return Err(err);
    }

    // Clean up legacy binaries and sudoers entries
    for old_bin in LEGACY_BINS {
        let p = Path::new(old_bin);
        if let Ok(meta) = fs::symlink_metadata(p) {
            if meta.file_type().is_file() {
                println!("Cleaning up legacy {old_bin}...");
                let _ = fs::remove_file(p);
            }
        }
    }
    for old_sf in LEGACY_SUDOERS {
        let p = Path::new(old_sf);
        if p.exists() {
            let _ = fs::remove_file(p);
        }
    }

    println!(
        "[3/4] Configuring passwordless sudo ONLY for {} ({})...",
        target_bin.display(),
        sudoers_path.display()
    );
    let tmp_sudoers = PathBuf::from(format!("/tmp/thermocap-smc.sudoers.{pid}.tmp"));
    let sudoers_content = format!(
        "# Managed by thermocap: allow {install_user} to control fans via thermocap-smc without a password prompt\n\
         {install_user} ALL=(root) NOPASSWD: {DEFAULT_HELPER_BIN}\n"
    );
    let sudoers_res = (|| -> Result<()> {
        {
            let mut f = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o440)
                .open(&tmp_sudoers)?;
            f.write_all(sudoers_content.as_bytes())?;
            f.sync_all()?;
        }
        chown_root_wheel(&tmp_sudoers)?;
        fs::set_permissions(&tmp_sudoers, fs::Permissions::from_mode(0o440))?;

        let check = Command::new("/usr/sbin/visudo")
            .args(["-cf"])
            .arg(&tmp_sudoers)
            .stdin(Stdio::null())
            .status()?;
        if !check.success() {
            return Err(ThermocapError::Setup(
                "visudo validation failed for generated sudoers file".to_string(),
            ));
        }

        if let Some(parent) = sudoers_path.parent() {
            fs::create_dir_all(parent)?;
        }
        // Copy across filesystems if /tmp and /etc are on different mounts, then atomic rename in /etc/sudoers.d
        let staged = sudoers_path.with_file_name(format!(".thermocap-smc.{pid}.tmp"));
        fs::copy(&tmp_sudoers, &staged)?;
        chown_root_wheel(&staged)?;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o440))?;
        fs::rename(&staged, sudoers_path)?;
        Ok(())
    })();
    let _ = fs::remove_file(&tmp_sudoers);
    sudoers_res?;

    println!("[4/4] Verifying thermocap-smc status...");
    let verify = Command::new(target_bin)
        .arg("status")
        .stdin(Stdio::null())
        .status()?;
    if !verify.success() {
        return Err(ThermocapError::Setup(
            "Installed helper failed 'status' verification".to_string(),
        ));
    }

    println!();
    println!(
        "Done! Native AppleSMC helper installed at {}.",
        target_bin.display()
    );
    println!("Run without sudo to verify:");
    println!("  thcap doctor");
    Ok(())
}

pub fn run_uninstall() -> Result<()> {
    if !is_root() {
        return Err(ThermocapError::Setup(
            "Please run with sudo: sudo thcap uninstall".to_string(),
        ));
    }

    let mut all_bins: Vec<&str> = vec![DEFAULT_HELPER_BIN];
    all_bins.extend_from_slice(LEGACY_BINS);

    for bin in all_bins {
        let p = Path::new(bin);
        if let Ok(meta) = fs::symlink_metadata(p) {
            if meta.file_type().is_file() {
                println!("Restoring macOS automatic fan control via {bin}...");
                let _ = Command::new(p).arg("auto").stdin(Stdio::null()).status();
                let _ = fs::remove_file(p);
            }
        }
    }

    let mut all_sudoers: Vec<&str> = vec![DEFAULT_SUDOERS_FILE];
    all_sudoers.extend_from_slice(LEGACY_SUDOERS);
    for sf in all_sudoers {
        let p = Path::new(sf);
        if p.exists() {
            let _ = fs::remove_file(p);
        }
    }

    println!("Uninstalled thermocap-smc helper and sudoers entries.");
    Ok(())
}
