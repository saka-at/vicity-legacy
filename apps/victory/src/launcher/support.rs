//! Offline problem reports for the launcher, including the standalone release executable.
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::io::{Read, Seek, SeekFrom};

use anyhow::Result;

pub(super) fn collect(root: &Path, data: &Path, exe: &Path) -> Result<PathBuf> {
    let temp = tempfile::tempdir()?;
    let scripts = temp.path().join("scripts");
    std::fs::create_dir(&scripts)?;
    let script = scripts.join("support-bundle.ps1");
    std::fs::write(&script, include_bytes!("../../../../scripts/support-bundle.ps1"))?;
    let shell = std::env::var_os("SystemRoot").ok_or_else(|| anyhow::anyhow!("Missing Windows directory"))?;
    // The collector accepts only these names for its optional executable hash.
    // Diagnostic builds often have a different name. They can still produce a report.
    let identity = exe.file_name().and_then(|n| n.to_str()).is_some_and(|n|
        n.eq_ignore_ascii_case("victory.exe") || n.eq_ignore_ascii_case("vicity.exe"));
    let identity = if identity && exe.is_file() { exe.as_os_str() } else { std::ffi::OsStr::new("") };
    let output = std::process::Command::new(Path::new(&shell).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command",
            "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); & $env:VICITY_COLLECTOR -VictoryExe $env:VICITY_REPORT_EXE"])
        .env("VICTORY_HOME", root).env("VICTORY_DATA_DIR", data)
        .env("VICITY_COLLECTOR", script).env("VICITY_REPORT_EXE", identity)
        .creation_flags(super::CREATE_NO_WINDOW).output()?;
    anyhow::ensure!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = std::str::from_utf8(&output.stdout)?;
    let zip = PathBuf::from(stdout.lines().last().unwrap_or("").trim());
    anyhow::ensure!(zip.parent() == Some(root.join("support").as_path()) && zip.is_file(), "Collector returned no support ZIP");
    Ok(zip)
}

const EXIT_MARKER: &str = "launcher-crash.txt";
const SEEN: &str = "launcher-seen-crash.txt";

pub(super) fn game_exit(root: &Path, code: u32) {
    let path = root.join(EXIT_MARKER);
    match code {
        0 => { let _ = std::fs::remove_file(path); }
        super::CANCELLED_CODE | super::REFUSED_CODE => {}
        _ => { let _ = std::fs::write(path, format!("{code:#010X}")); }
    }
}

/// The runtime also writes console-close and low-memory notices to crashes.log.
/// Identify actual reports by the header written by the loader's crash logger.
/// The byte offset distinguishes two reports from the same process in the same second.
fn crash_signature(file: &Path) -> Option<(u64, u32, u64)> {
    let info = std::fs::symlink_metadata(file).ok()?;
    if !info.is_file() || info.len() == 0 { return None; }
    let mut file = std::fs::File::open(file).ok()?;
    let start = info.len().saturating_sub(128 * 1024);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    file.take(128 * 1024).read_to_end(&mut tail).ok()?;
    let mut offset = start;
    let mut latest = None;
    for line in tail.split_inclusive(|&b| b == b'\n') {
        if let Some((stamp, pid)) = std::str::from_utf8(line).ok()
            .and_then(|line| line.trim_end().strip_prefix("unix time "))
            .and_then(|line| line.split_once(", process "))
            && let (Ok(stamp), Ok(pid)) = (stamp.parse(), pid.parse())
        {
            latest = Some((stamp, pid, offset));
        }
        offset += line.len() as u64;
    }
    latest
}

fn latest_crash(data: &Path) -> Option<(u64, u32, u64)> {
    std::fs::read_dir(data).ok()?.flatten().filter_map(|entry| {
        let name = entry.file_name();
        let name = name.to_str()?;
        if name.len() != 8 || !name.bytes().all(|b| b.is_ascii_hexdigit()) || !entry.file_type().ok()?.is_dir() {
            return None;
        }
        crash_signature(&entry.path().join("crashes.log"))
    }).max()
}

pub(super) fn notice(root: &Path, data: &Path) -> Option<String> {
    let exit = std::fs::read_to_string(root.join(EXIT_MARKER)).ok()
        .and_then(|text| u32::from_str_radix(text.trim().strip_prefix("0x")?, 16).ok());
    let recent_log = latest_crash(data).is_some_and(|(stamp, pid, offset)| {
        let signature = format!("{stamp}-{pid}-{offset}");
        let seen = root.join(SEEN);
        if std::fs::read_to_string(&seen).ok().as_ref() == Some(&signature) { return false; }
        let _ = std::fs::write(seen, signature);
        true
    });
    if let Some(code) = exit {
        Some(format!("Last game exited with {code:#010X}. Choose Report a problem for a support ZIP."))
    } else {
        recent_log.then(|| "A game crash was recorded. Choose Report a problem for a support ZIP.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_handles_failed_exits_and_new_crash_logs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let data = root.join("data");
        let title = data.join("12345678");
        std::fs::create_dir_all(&title).unwrap();
        assert!(notice(root, &data).is_none());
        game_exit(root, super::super::CANCELLED_CODE);
        assert!(notice(root, &data).is_none());
        game_exit(root, 0xC0000005);
        assert!(notice(root, &data).unwrap().contains("0xC0000005"));
        game_exit(root, 0);
        std::fs::write(title.join("crashes.log"), "the console window was closed\n").unwrap();
        assert!(notice(root, &data).is_none());
        std::fs::write(title.join("crashes.log"), "unix time 17, process 3\nsynthetic crash\n").unwrap();
        assert!(notice(root, &data).unwrap().contains("crash was recorded"));
        assert!(notice(root, &data).is_none());
    }

    #[test]
    fn standalone_collector_returns_a_local_zip() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let exe = root.join("victory.exe");
        std::fs::write(&exe, b"synthetic identity").unwrap();
        let zip = collect(root, &root.join("data"), &exe).unwrap();
        assert_eq!(zip.parent(), Some(root.join("support").as_path()));
        assert!(std::fs::read(zip).unwrap().starts_with(b"PK"));
    }
}
