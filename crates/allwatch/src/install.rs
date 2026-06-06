//! OS autostart integration: launchd (macOS), systemd-user (Linux),
//! Task Scheduler (Windows).

use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};

use allwatch_core::paths;

const LABEL: &str = "ch.devedis.allwatch";

fn exe() -> Result<PathBuf> {
    std::env::current_exe().context("locating the allwatch executable")
}

/// Install autostart for the current user. When `now` is true, also start it.
pub fn install(now: bool) -> Result<()> {
    let exe = exe()?;
    if cfg!(target_os = "macos") {
        install_launchd(&exe, now)
    } else if cfg!(target_os = "linux") {
        install_systemd(&exe, now)
    } else if cfg!(target_os = "windows") {
        install_schtasks(&exe, now)
    } else {
        bail!("autostart is not supported on this platform")
    }
}

/// Remove autostart for the current user.
pub fn uninstall() -> Result<()> {
    if cfg!(target_os = "macos") {
        uninstall_launchd()
    } else if cfg!(target_os = "linux") {
        uninstall_systemd()
    } else if cfg!(target_os = "windows") {
        uninstall_schtasks()
    } else {
        bail!("autostart is not supported on this platform")
    }
}

// --- macOS -----------------------------------------------------------------

fn launchd_plist_path() -> Result<PathBuf> {
    let home = paths::home_dir().ok_or_else(|| anyhow!("cannot determine home directory"))?;
    Ok(home
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist")))
}

fn install_launchd(exe: &std::path::Path, now: bool) -> Result<()> {
    let plist = launchd_plist_path()?;
    if let Some(parent) = plist.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let log_dir = paths::log_dir()?;
    std::fs::create_dir_all(&log_dir)?;
    let out = log_dir.join("launchd.out.log");
    let err = log_dir.join("launchd.err.log");

    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>{label}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
        <string>daemon</string>
    </array>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><true/>
    <key>StandardOutPath</key><string>{out}</string>
    <key>StandardErrorPath</key><string>{err}</string>
</dict>
</plist>
"#,
        label = LABEL,
        exe = exe.display(),
        out = out.display(),
        err = err.display(),
    );
    std::fs::write(&plist, body)?;
    println!("wrote {}", plist.display());

    if now {
        let _ = Command::new("launchctl").arg("unload").arg(&plist).status();
        let status = Command::new("launchctl")
            .arg("load")
            .arg("-w")
            .arg(&plist)
            .status()?;
        if !status.success() {
            bail!("launchctl load failed");
        }
        println!("daemon loaded via launchd");
    } else {
        println!(
            "run `launchctl load -w {}` to start at login",
            plist.display()
        );
    }
    Ok(())
}

fn uninstall_launchd() -> Result<()> {
    let plist = launchd_plist_path()?;
    if plist.exists() {
        let _ = Command::new("launchctl").arg("unload").arg(&plist).status();
        std::fs::remove_file(&plist)?;
        println!("removed {}", plist.display());
    } else {
        println!("no launchd agent installed");
    }
    Ok(())
}

// --- Linux -----------------------------------------------------------------

fn systemd_unit_path() -> Result<PathBuf> {
    let home = paths::home_dir().ok_or_else(|| anyhow!("cannot determine home directory"))?;
    Ok(home.join(".config/systemd/user/allwatch.service"))
}

fn install_systemd(exe: &std::path::Path, now: bool) -> Result<()> {
    let unit = systemd_unit_path()?;
    if let Some(parent) = unit.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = format!(
        "[Unit]\n\
         Description=allwatch local file history daemon\n\
         After=default.target\n\n\
         [Service]\n\
         ExecStart={exe} daemon\n\
         Restart=on-failure\n\
         RestartSec=5\n\n\
         [Install]\n\
         WantedBy=default.target\n",
        exe = exe.display(),
    );
    std::fs::write(&unit, body)?;
    println!("wrote {}", unit.display());

    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .status();
    if now {
        let status = Command::new("systemctl")
            .args(["--user", "enable", "--now", "allwatch.service"])
            .status()?;
        if !status.success() {
            bail!("systemctl enable --now failed");
        }
        println!("daemon enabled and started via systemd");
    } else {
        let _ = Command::new("systemctl")
            .args(["--user", "enable", "allwatch.service"])
            .status();
        println!("enabled at login; start now with `systemctl --user start allwatch.service`");
    }
    Ok(())
}

fn uninstall_systemd() -> Result<()> {
    let unit = systemd_unit_path()?;
    let _ = Command::new("systemctl")
        .args(["--user", "disable", "--now", "allwatch.service"])
        .status();
    if unit.exists() {
        std::fs::remove_file(&unit)?;
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .status();
        println!("removed {}", unit.display());
    } else {
        println!("no systemd unit installed");
    }
    Ok(())
}

// --- Windows ---------------------------------------------------------------

fn install_schtasks(exe: &std::path::Path, now: bool) -> Result<()> {
    let tr = format!("\"{}\" daemon", exe.display());
    let status = Command::new("schtasks")
        .args([
            "/Create", "/SC", "ONLOGON", "/TN", "allwatch", "/TR", &tr, "/F",
        ])
        .status()?;
    if !status.success() {
        bail!("schtasks /Create failed");
    }
    println!("registered scheduled task `allwatch` (runs at logon)");
    if now {
        let _ = Command::new("schtasks")
            .args(["/Run", "/TN", "allwatch"])
            .status();
        println!("started the daemon task");
    }
    Ok(())
}

fn uninstall_schtasks() -> Result<()> {
    let status = Command::new("schtasks")
        .args(["/Delete", "/TN", "allwatch", "/F"])
        .status()?;
    if status.success() {
        println!("removed scheduled task `allwatch`");
    } else {
        println!("no scheduled task to remove");
    }
    Ok(())
}
