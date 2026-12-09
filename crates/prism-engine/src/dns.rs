//! Points the OS resolver at the config's `DNS =` servers while connected.
//!
//! macOS: every enabled network service gets the servers (old values are
//! backed up to a file so a crash can be repaired on next start).
//! Windows: the servers are set on the TUN adapter itself (see `tunnel.rs`),
//! which disappears on disconnect, so nothing needs restoring.

use std::net::IpAddr;
use std::path::Path;

#[cfg(target_os = "macos")]
mod imp {
    use std::collections::BTreeMap;
    use std::net::IpAddr;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn backup_file(state: &Path) -> PathBuf {
        state.join("dns-backup.json")
    }

    fn networksetup(args: &[&str]) -> Option<String> {
        let out = Command::new("/usr/sbin/networksetup").args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn services() -> Vec<String> {
        networksetup(&["-listallnetworkservices"])
            .unwrap_or_default()
            .lines()
            .skip(1) // "An asterisk (*) denotes that a network service is disabled."
            .filter(|l| !l.starts_with('*') && !l.trim().is_empty())
            .map(str::to_string)
            .collect()
    }

    fn current_dns(service: &str) -> Vec<String> {
        networksetup(&["-getdnsservers", service])
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| l.parse::<IpAddr>().is_ok())
            .map(str::to_string)
            .collect()
    }

    fn set_dns(service: &str, servers: &[String]) {
        let mut args = vec!["-setdnsservers", service];
        if servers.is_empty() {
            args.push("Empty");
        } else {
            args.extend(servers.iter().map(String::as_str));
        }
        networksetup(&args);
    }

    fn flush() {
        let _ = Command::new("/usr/bin/dscacheutil").arg("-flushcache").status();
        let _ = Command::new("/usr/bin/killall").args(["-HUP", "mDNSResponder"]).status();
    }

    pub fn apply(state: &Path, servers: &[IpAddr]) {
        let _ = std::fs::create_dir_all(state);
        let file = backup_file(state);
        if !file.exists() {
            let backup: BTreeMap<String, Vec<String>> = services()
                .into_iter()
                .map(|s| {
                    let d = current_dns(&s);
                    (s, d)
                })
                .collect();
            if let Ok(json) = serde_json::to_vec(&backup) {
                let _ = std::fs::write(&file, json);
            }
        }
        let servers: Vec<String> = servers.iter().map(IpAddr::to_string).collect();
        for service in services() {
            set_dns(&service, &servers);
        }
        flush();
    }

    pub fn restore(state: &Path) {
        let file = backup_file(state);
        let Ok(data) = std::fs::read(&file) else { return };
        if let Ok(backup) = serde_json::from_slice::<BTreeMap<String, Vec<String>>>(&data) {
            for (service, servers) in backup {
                set_dns(&service, &servers);
            }
            flush();
        }
        let _ = std::fs::remove_file(file);
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod imp {
    use std::net::IpAddr;
    use std::path::Path;

    pub fn apply(_state: &Path, _servers: &[IpAddr]) {}
    pub fn restore(_state: &Path) {}
}

pub fn apply(state: &Path, servers: &[IpAddr]) {
    if !servers.is_empty() {
        imp::apply(state, servers)
    }
}

/// Restores the saved DNS settings. Also called at startup, in case a
/// previous session died before restoring.
pub fn restore(state: &Path) {
    imp::restore(state)
}

/// Linux. With systemd-resolved behind /etc/resolv.conf, the servers go on
/// the tunnel interface with the catch-all `~.` domain, so every lookup uses
/// them; they vanish with the interface. Otherwise /etc/resolv.conf becomes a
/// link to a file of ours while connected (NetworkManager and friends leave a
/// foreign link alone) and is put back afterwards; a backup in the state
/// directory repairs it after a crash.
#[cfg(target_os = "linux")]
mod imp {
    use std::net::IpAddr;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use crate::net::linux::TUN;

    const RESOLV: &str = "/etc/resolv.conf";

    /// What /etc/resolv.conf was: a link's target, or the file's contents.
    fn backup_link(state: &Path) -> PathBuf {
        state.join("resolv.conf.link")
    }
    fn backup_file(state: &Path) -> PathBuf {
        state.join("resolv.conf.backup")
    }
    fn ours(state: &Path) -> PathBuf {
        state.join("resolv.conf")
    }

    fn resolvectl(args: &[&str]) -> bool {
        Command::new("resolvectl").args(args).output().map(|o| o.status.success()).unwrap_or(false)
    }

    fn uses_resolved() -> bool {
        let link = std::fs::read_link(RESOLV).map(|t| t.to_string_lossy().contains("systemd/resolve")).unwrap_or(false);
        let stub = std::fs::read_to_string(RESOLV).map(|t| t.contains("127.0.0.53")).unwrap_or(false);
        (link || stub) && resolvectl(&["status", TUN])
    }

    pub fn apply(state: &Path, servers: &[IpAddr]) {
        if uses_resolved() {
            let mut args = vec!["dns".to_string(), TUN.to_string()];
            args.extend(servers.iter().map(IpAddr::to_string));
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            if resolvectl(&args) {
                resolvectl(&["domain", TUN, "~."]);
                resolvectl(&["default-route", TUN, "yes"]);
                resolvectl(&["flush-caches"]);
                return;
            }
        }
        let _ = std::fs::create_dir_all(state);
        if !backup_link(state).exists() && !backup_file(state).exists() {
            let saved = match std::fs::read_link(RESOLV) {
                Ok(target) => std::fs::write(backup_link(state), target.to_string_lossy().as_bytes()),
                Err(_) => match std::fs::read(RESOLV) {
                    Ok(data) => std::fs::write(backup_file(state), data),
                    Err(_) => Ok(()), // there was none
                },
            };
            if saved.is_err() {
                return; // never replace what can't be put back
            }
        }
        let mut text = String::from("# Prism: the VPN's DNS while connected (put back on disconnect)\n");
        for s in servers {
            text.push_str(&format!("nameserver {s}\n"));
        }
        if std::fs::write(ours(state), text).is_err() {
            return;
        }
        let tmp = Path::new("/etc/.resolv.conf.prism");
        let _ = std::fs::remove_file(tmp);
        if std::os::unix::fs::symlink(ours(state), tmp).is_ok() {
            let _ = std::fs::rename(tmp, RESOLV);
        }
    }

    pub fn restore(state: &Path) {
        let tmp = Path::new("/etc/.resolv.conf.prism");
        let _ = std::fs::remove_file(tmp);
        if let Ok(target) = std::fs::read_to_string(backup_link(state)) {
            if std::os::unix::fs::symlink(target.trim_end_matches('\n'), tmp).is_ok() && std::fs::rename(tmp, RESOLV).is_ok() {
                let _ = std::fs::remove_file(backup_link(state));
            }
        } else if let Ok(data) = std::fs::read(backup_file(state)) {
            if std::fs::write(tmp, data).is_ok() && std::fs::rename(tmp, RESOLV).is_ok() {
                let _ = std::fs::remove_file(backup_file(state));
            }
        } else if std::fs::read_link(RESOLV).is_ok_and(|t| t == ours(state)) {
            // no backup: there was no resolv.conf before us
            let _ = std::fs::remove_file(RESOLV);
        }
        let _ = std::fs::remove_file(ours(state));
    }
}
