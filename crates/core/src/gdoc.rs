pub const GOOGLE_DOC_MIME: &str = "application/vnd.google-apps.document";
pub const GOOGLE_SHEET_MIME: &str = "application/vnd.google-apps.spreadsheet";
pub const GOOGLE_SLIDES_MIME: &str = "application/vnd.google-apps.presentation";
pub const GOOGLE_DRAWING_MIME: &str = "application/vnd.google-apps.drawing";
pub const GOOGLE_FORM_MIME: &str = "application/vnd.google-apps.form";
pub const GOOGLE_FOLDER_MIME: &str = "application/vnd.google-apps.folder";
pub const GOOGLE_SHORTCUT_MIME: &str = "application/vnd.google-apps.shortcut";

pub fn is_google_doc_mime(mime: &str) -> bool {
    mime.starts_with("application/vnd.google-apps.")
        && mime != GOOGLE_FOLDER_MIME
        && mime != GOOGLE_SHORTCUT_MIME
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StubFormat {
    Desktop,
    Webloc,
}

impl StubFormat {
    pub const fn native() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::Webloc
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::Desktop
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Desktop => ".desktop",
            Self::Webloc => ".webloc",
        }
    }
}

pub fn gdoc_desktop_filename(name: &str) -> String {
    if name.ends_with(".desktop") {
        name.to_string()
    } else {
        format!("{name}.desktop")
    }
}

pub fn gdoc_webloc_filename(name: &str) -> String {
    if name.ends_with(".webloc") {
        name.to_string()
    } else {
        format!("{name}.webloc")
    }
}

pub fn gdoc_stub_filename(format: StubFormat, name: &str) -> String {
    match format {
        StubFormat::Desktop => gdoc_desktop_filename(name),
        StubFormat::Webloc => gdoc_webloc_filename(name),
    }
}

pub fn gdoc_icon_name(mime_type: &str) -> &'static str {
    match mime_type {
        GOOGLE_DOC_MIME => "x-office-document",
        GOOGLE_SHEET_MIME => "x-office-spreadsheet",
        GOOGLE_SLIDES_MIME => "x-office-presentation",
        GOOGLE_DRAWING_MIME => "image-x-generic",
        _ => "text-html",
    }
}

pub fn render_gdoc_desktop_stub(
    name: &str,
    mime_type: &str,
    web_view_link: Option<&str>,
    remote_id: &str,
) -> Vec<u8> {
    let fallback_url = format!("https://drive.google.com/open?id={remote_id}");
    let url = web_view_link.unwrap_or(&fallback_url);
    let safe_name = name.replace(['\r', '\n'], " ");
    let icon = gdoc_icon_name(mime_type);
    format!(
        "[Desktop Entry]\nType=Link\nVersion=1.0\nName={safe_name}\nURL={url}\nIcon={icon}\nComment=Google Drive web document ({mime_type})\n"
    )
    .into_bytes()
}

fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

pub fn render_gdoc_webloc_stub(
    _name: &str,
    _mime_type: &str,
    web_view_link: Option<&str>,
    remote_id: &str,
) -> Vec<u8> {
    let fallback_url = format!("https://drive.google.com/open?id={remote_id}");
    let url = web_view_link.unwrap_or(&fallback_url);
    let escaped = xml_escape(url);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>URL</key>\n\
         \t<string>{escaped}</string>\n\
         </dict>\n\
         </plist>\n"
    )
    .into_bytes()
}

pub fn render_gdoc_stub(
    format: StubFormat,
    name: &str,
    mime_type: &str,
    web_view_link: Option<&str>,
    remote_id: &str,
) -> Vec<u8> {
    match format {
        StubFormat::Desktop => render_gdoc_desktop_stub(name, mime_type, web_view_link, remote_id),
        StubFormat::Webloc => render_gdoc_webloc_stub(name, mime_type, web_view_link, remote_id),
    }
}

pub fn render_native_gdoc_stub(
    name: &str,
    mime_type: &str,
    web_view_link: Option<&str>,
    remote_id: &str,
) -> Vec<u8> {
    render_gdoc_stub(StubFormat::native(), name, mime_type, web_view_link, remote_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_google_doc_mimes() {
        assert!(is_google_doc_mime(GOOGLE_DOC_MIME));
        assert!(is_google_doc_mime(GOOGLE_SHEET_MIME));
        assert!(is_google_doc_mime(GOOGLE_SLIDES_MIME));
        assert!(!is_google_doc_mime(GOOGLE_FOLDER_MIME));
        assert!(!is_google_doc_mime(GOOGLE_SHORTCUT_MIME));
        assert!(!is_google_doc_mime("application/pdf"));
    }

    #[test]
    fn renders_desktop_stub_deterministically() {
        let a = render_gdoc_desktop_stub(
            "Roadmap",
            GOOGLE_DOC_MIME,
            Some("https://docs.google.com/document/d/abc/edit"),
            "abc",
        );
        let b = render_gdoc_desktop_stub(
            "Roadmap",
            GOOGLE_DOC_MIME,
            Some("https://docs.google.com/document/d/abc/edit"),
            "abc",
        );
        assert_eq!(a, b);
        let s = String::from_utf8(a).unwrap();
        assert!(s.contains("[Desktop Entry]"));
        assert!(s.contains("Type=Link"));
        assert!(s.contains("Name=Roadmap"));
        assert!(s.contains("URL=https://docs.google.com/document/d/abc/edit"));
    }

    #[test]
    fn renders_webloc_stub_with_xml_escaping() {
        let bytes = render_gdoc_webloc_stub(
            "Q1 & Q2",
            GOOGLE_DOC_MIME,
            Some("https://docs.google.com/document/d/abc/edit?a=1&b=<2>"),
            "abc",
        );
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.contains("<plist version=\"1.0\">"));
        assert!(s.contains("<key>URL</key>"));
        assert!(s.contains("<string>https://docs.google.com/document/d/abc/edit?a=1&amp;b=&lt;2&gt;</string>"));
        assert!(s.ends_with("</plist>\n"));
    }

    #[test]
    fn appends_stub_extension_once() {
        assert_eq!(gdoc_desktop_filename("Plan"), "Plan.desktop");
        assert_eq!(gdoc_desktop_filename("Plan.desktop"), "Plan.desktop");
        assert_eq!(gdoc_webloc_filename("Plan"), "Plan.webloc");
        assert_eq!(gdoc_webloc_filename("Plan.webloc"), "Plan.webloc");
        assert_eq!(gdoc_stub_filename(StubFormat::Webloc, "Deck"), "Deck.webloc");
        assert_eq!(gdoc_stub_filename(StubFormat::Desktop, "Deck"), "Deck.desktop");
    }
}
