pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit_idx = 0usize;
    while value >= 1024.0 && unit_idx < UNITS.len() - 1 {
        value /= 1024.0;
        unit_idx += 1;
    }
    format!("{value:.1} {}", UNITS[unit_idx])
}

pub fn format_relative_time(epoch_secs: i64, now_secs: i64) -> String {
    let delta = now_secs.saturating_sub(epoch_secs);
    if delta < 5 {
        "Just now".to_string()
    } else if delta < 60 {
        format!("{delta}s ago")
    } else if delta < 3600 {
        format!("{}m ago", delta / 60)
    } else if delta < 86_400 {
        format!("{}h ago", delta / 3600)
    } else {
        format!("{}d ago", delta / 86_400)
    }
}

pub fn path_breadcrumbs(path: &str) -> Vec<(String, String)> {
    let mut crumbs = vec![("My Drive".to_string(), "/".to_string())];
    let mut accum = String::new();
    for segment in path.split('/').filter(|s| !s.is_empty()) {
        accum.push('/');
        accum.push_str(segment);
        crumbs.push((segment.to_string(), accum.clone()));
    }
    crumbs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_across_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(format_bytes((2.5 * 1024.0 * 1024.0 * 1024.0) as u64), "2.5 GiB");
        assert_eq!(format_bytes(2 * 1024u64.pow(4)), "2.0 TiB");
    }

    #[test]
    fn formats_relative_timestamps() {
        assert_eq!(format_relative_time(100, 100), "Just now");
        assert_eq!(format_relative_time(100, 104), "Just now");
        assert_eq!(format_relative_time(100, 145), "45s ago");
        assert_eq!(format_relative_time(100, 280), "3m ago");
        assert_eq!(format_relative_time(100, 7300), "2h ago");
        assert_eq!(format_relative_time(100, 100 + 3 * 86_400), "3d ago");
        assert_eq!(format_relative_time(200, 100), "Just now");
    }

    #[test]
    fn builds_path_breadcrumbs() {
        assert_eq!(
            path_breadcrumbs("/"),
            vec![("My Drive".to_string(), "/".to_string())]
        );
        assert_eq!(
            path_breadcrumbs("/Projects/Rust"),
            vec![
                ("My Drive".to_string(), "/".to_string()),
                ("Projects".to_string(), "/Projects".to_string()),
                ("Rust".to_string(), "/Projects/Rust".to_string()),
            ]
        );
        assert_eq!(
            path_breadcrumbs("Projects//Rust/"),
            vec![
                ("My Drive".to_string(), "/".to_string()),
                ("Projects".to_string(), "/Projects".to_string()),
                ("Rust".to_string(), "/Projects/Rust".to_string()),
            ]
        );
    }
}
