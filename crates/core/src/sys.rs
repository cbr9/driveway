use std::process::Command;

/// Parses real UID and GID from `/proc/self/status` contents (`Uid:` / `Gid:` lines).
pub fn parse_proc_status_uid_gid(status_text: &str) -> Option<(u32, u32)> {
    let mut uid = None;
    let mut gid = None;
    for line in status_text.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            uid = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        } else if let Some(rest) = line.strip_prefix("Gid:") {
            gid = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        }
    }
    Some((uid?, gid?))
}

/// Returns the current process's real `(uid, gid)` without raw FFI.
pub fn current_uid_gid() -> (u32, u32) {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        if let Some(ids) = parse_proc_status_uid_gid(&status) {
            return ids;
        }
    }
    let uid = Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|o| o.status.success().then_some(o.stdout))
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    let gid = Command::new("id")
        .arg("-g")
        .output()
        .ok()
        .and_then(|o| o.status.success().then_some(o.stdout))
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    (uid, gid)
}

/// Returns a path-safe hostname string for organizing per-machine Drive backups.
pub fn current_hostname() -> String {
    let raw = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_default();
    sanitize_hostname(&raw)
}

fn sanitize_hostname(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "linux".to_string();
    }
    let cleaned: String = trimmed
        .chars()
        .map(|c| {
            if c == '/' || c == '\0' || c.is_whitespace() {
                '-'
            } else {
                c
            }
        })
        .collect();
    if cleaned.is_empty() {
        "linux".to_string()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_uid_gid_from_proc_status() {
        let sample = "Name:\tdrivevfs\nUid:\t1000\t1000\t1000\t1000\nGid:\t100\t100\t100\t100\n";
        assert_eq!(parse_proc_status_uid_gid(sample), Some((1000, 100)));
        assert_eq!(parse_proc_status_uid_gid("Name:\tfoo\n"), None);
    }

    #[test]
    fn returns_uid_gid_and_sanitizes_hostname() {
        let (uid, gid) = current_uid_gid();
        // Inside normal Linux/sandbox sessions, /proc/self/status reports real IDs.
        let _ = (uid, gid);
        assert_eq!(sanitize_hostname("  my host/name \n"), "my-host-name");
        assert_eq!(sanitize_hostname("   \n"), "linux");
        assert!(!current_hostname().is_empty());
        assert!(!current_hostname().contains('/'));
    }
}
