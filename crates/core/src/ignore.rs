pub const DEFAULT_BACKUP_EXCLUDES: &[&str] = &[
    "target/",
    "node_modules/",
    ".git/",
    "*.tmp",
    "*.swp",
    "*~",
    ".DS_Store",
];

pub fn default_backup_excludes() -> Vec<String> {
    DEFAULT_BACKUP_EXCLUDES
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// Returns `true` when `rel_path` (slash-separated relative to backup root) matches any
/// `.gitignore`-style exclude pattern. Empty entries and `#` comments are skipped.
pub fn is_excluded(rel_path: &str, is_dir: bool, patterns: &[String]) -> bool {
    let norm = rel_path.trim_matches('/');
    if norm.is_empty() {
        return false;
    }
    let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    let Some(&file_name) = parts.last() else {
        return false;
    };

    for raw in patterns {
        let pat = raw.trim();
        if pat.is_empty() || pat.starts_with('#') {
            continue;
        }
        if let Some(dir_pat) = pat.strip_suffix('/') {
            let trimmed = dir_pat.trim_matches('/');
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.contains('/') {
                if norm == trimmed || norm.starts_with(&format!("{trimmed}/")) {
                    return true;
                }
            } else if parts
                .iter()
                .enumerate()
                .any(|(idx, seg)| (is_dir || idx + 1 < parts.len()) && glob_match(trimmed, seg))
            {
                return true;
            }
            continue;
        }

        if pat.contains('/') {
            let trimmed = pat.trim_start_matches('/');
            if glob_match(trimmed, norm) {
                return true;
            }
        } else if glob_match(pat, file_name) {
            return true;
        }
    }
    false
}

/// Pure safe glob matcher supporting `*` (any substring) and `?` (single char).
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_default_and_custom_exclude_patterns() {
        let pats = default_backup_excludes();
        assert!(is_excluded("target", true, &pats));
        assert!(is_excluded("app/target/debug/bin", false, &pats));
        assert!(is_excluded("web/node_modules/pkg/index.js", false, &pats));
        assert!(is_excluded(".git/HEAD", false, &pats));
        assert!(is_excluded("notes/draft.tmp", false, &pats));
        assert!(is_excluded("foo.swp", false, &pats));
        assert!(is_excluded("backup~", false, &pats));
        assert!(is_excluded("sub/.DS_Store", false, &pats));
        assert!(!is_excluded("notes/target", false, &pats));
        assert!(!is_excluded("notes/report.pdf", false, &pats));

        let custom = vec![
            "# comment".into(),
            "  ".into(),
            "build/out/".into(),
            "logs/*.log".into(),
            "file?.txt".into(),
        ];
        assert!(is_excluded("build/out/app", false, &custom));
        assert!(is_excluded("logs/err.log", false, &custom));
        assert!(is_excluded("dir/file1.txt", false, &custom));
        assert!(!is_excluded("dir/file12.txt", false, &custom));
    }
}
