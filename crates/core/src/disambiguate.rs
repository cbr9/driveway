use std::collections::{HashMap, HashSet};

use crate::gdoc::{gdoc_stub_filename, StubFormat};
use crate::model::NodeKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiblingEntry {
    pub remote_id: String,
    pub raw_name: String,
    pub kind: NodeKind,
    pub created_at: i64,
}

pub fn sanitize_name(name: &str) -> String {
    let sanitized: String = name
        .chars()
        .map(|c| match c {
            '/' | '\0' => '_',
            other => other,
        })
        .collect();
    match sanitized.as_str() {
        "" => "untitled".to_string(),
        "." => "_".to_string(),
        ".." => "__".to_string(),
        _ => sanitized,
    }
}

pub fn base_display_name(raw_name: &str, kind: NodeKind) -> String {
    let sanitized = sanitize_name(raw_name);
    if kind == NodeKind::GoogleDocStub {
        gdoc_stub_filename(StubFormat::native(), &sanitized)
    } else {
        sanitized
    }
}

fn split_stem_and_ext(name: &str) -> (&str, &str) {
    if let Some(stem) = name.strip_suffix(".desktop") {
        return (stem, ".desktop");
    }
    if let Some(stem) = name.strip_suffix(".webloc") {
        return (stem, ".webloc");
    }
    if let Some(idx) = name.rfind('.') {
        if idx > 0 {
            return (&name[..idx], &name[idx..]);
        }
    }
    (name, "")
}

pub fn disambiguate_siblings(items: &[SiblingEntry]) -> HashMap<String, String> {
    let mut sorted: Vec<&SiblingEntry> = items.iter().collect();
    sorted.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.remote_id.cmp(&b.remote_id))
    });

    let mut used: HashSet<String> = HashSet::new();
    let mut result: HashMap<String, String> = HashMap::with_capacity(sorted.len());

    for entry in sorted {
        let base = base_display_name(&entry.raw_name, entry.kind);
        if used.insert(base.clone()) {
            result.insert(entry.remote_id.clone(), base);
            continue;
        }

        let (stem, ext) = split_stem_and_ext(&base);
        let id_clean: String = entry
            .remote_id
            .chars()
            .filter(|c| *c != '/' && *c != '\0')
            .collect();
        let mut suffix_len = 6usize.min(id_clean.len()).max(1);
        let candidate = 'outer: loop {
            let short_id = if id_clean.is_empty() {
                "dup"
            } else {
                &id_clean[..suffix_len.min(id_clean.len())]
            };
            let cand = format!("{stem} ({short_id}){ext}");
            if used.insert(cand.clone()) {
                break cand;
            }
            if suffix_len >= id_clean.len() {
                let mut n = 2usize;
                loop {
                    let fallback = format!("{stem} ({short_id}-{n}){ext}");
                    if used.insert(fallback.clone()) {
                        break 'outer fallback;
                    }
                    n += 1;
                }
            } else {
                suffix_len += 2;
            }
        };
        result.insert(entry.remote_id.clone(), candidate);
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_forbidden_posix_names() {
        assert_eq!(sanitize_name("a/b\0c"), "a_b_c");
        assert_eq!(sanitize_name("."), "_");
        assert_eq!(sanitize_name(".."), "__");
        assert_eq!(sanitize_name(""), "untitled");
    }

    #[test]
    fn disambiguates_duplicate_files_deterministically() {
        let entries = vec![
            SiblingEntry {
                remote_id: "id_bbb222".into(),
                raw_name: "report.pdf".into(),
                kind: NodeKind::File,
                created_at: 20,
            },
            SiblingEntry {
                remote_id: "id_aaa111".into(),
                raw_name: "report.pdf".into(),
                kind: NodeKind::File,
                created_at: 10,
            },
            SiblingEntry {
                remote_id: "id_aaa999".into(),
                raw_name: "report.pdf".into(),
                kind: NodeKind::File,
                created_at: 20,
            },
        ];

        let map = disambiguate_siblings(&entries);
        assert_eq!(map["id_aaa111"], "report.pdf");
        assert_eq!(map["id_aaa999"], "report (id_aaa).pdf");
        assert_eq!(map["id_bbb222"], "report (id_bbb).pdf");
    }

    #[test]
    fn extends_short_id_on_prefix_collision() {
        let entries = vec![
            SiblingEntry {
                remote_id: "abcdef1111".into(),
                raw_name: "notes".into(),
                kind: NodeKind::File,
                created_at: 1,
            },
            SiblingEntry {
                remote_id: "abcdef2222".into(),
                raw_name: "notes".into(),
                kind: NodeKind::File,
                created_at: 2,
            },
            SiblingEntry {
                remote_id: "abcdef3333".into(),
                raw_name: "notes".into(),
                kind: NodeKind::File,
                created_at: 3,
            },
        ];
        let map = disambiguate_siblings(&entries);
        assert_eq!(map["abcdef1111"], "notes");
        assert_eq!(map["abcdef2222"], "notes (abcdef)");
        assert_eq!(map["abcdef3333"], "notes (abcdef33)");
    }

    #[test]
    fn preserves_native_stub_suffix_for_duplicate_gdocs() {
        let entries = vec![
            SiblingEntry {
                remote_id: "doc_111111".into(),
                raw_name: "Spec".into(),
                kind: NodeKind::GoogleDocStub,
                created_at: 1,
            },
            SiblingEntry {
                remote_id: "doc_222222".into(),
                raw_name: "Spec".into(),
                kind: NodeKind::GoogleDocStub,
                created_at: 2,
            },
        ];
        let ext = StubFormat::native().extension();
        let map = disambiguate_siblings(&entries);
        assert_eq!(map["doc_111111"], format!("Spec{ext}"));
        assert_eq!(map["doc_222222"], format!("Spec (doc_22){ext}"));
    }

    #[test]
    fn preserves_webloc_suffix() {
        assert_eq!(split_stem_and_ext("Spec.webloc"), ("Spec", ".webloc"));
        let entries = vec![
            SiblingEntry {
                remote_id: "doc_111111".into(),
                raw_name: "Spec.webloc".into(),
                kind: NodeKind::File,
                created_at: 1,
            },
            SiblingEntry {
                remote_id: "doc_222222".into(),
                raw_name: "Spec.webloc".into(),
                kind: NodeKind::File,
                created_at: 2,
            },
        ];
        let map = disambiguate_siblings(&entries);
        assert_eq!(map["doc_111111"], "Spec.webloc");
        assert_eq!(map["doc_222222"], "Spec (doc_22).webloc");
    }
}
