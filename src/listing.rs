//! Reading folders and describing what is in them.

use std::cmp::Ordering;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Attrs {
    pub hidden: bool,
    pub system: bool,
    pub readonly: bool,
    pub archive: bool,
    pub compressed: bool,
    pub link: bool,
}

impl Attrs {
    /// Short attribute string in the style of `attrib`: H S R A C L.
    pub fn short(&self) -> String {
        let mut s = String::new();
        for (on, c) in [
            (self.hidden, 'H'),
            (self.system, 'S'),
            (self.readonly, 'R'),
            (self.archive, 'A'),
            (self.compressed, 'C'),
            (self.link, 'L'),
        ] {
            if on {
                s.push(c);
            }
        }
        s
    }
}

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub attrs: Attrs,
    pub link_target: Option<PathBuf>,
    pub kind: String,
    /// Parent folder, shown for search results.
    pub folder: Option<String>,
    pub meta_loaded: bool,
}

impl Entry {
    pub fn from_meta(path: PathBuf, name: String, md: &Metadata) -> Entry {
        let (attrs, is_dir) = attrs_of(&path, &name, md);
        let link_target = if attrs.link {
            std::fs::read_link(&path).ok()
        } else {
            None
        };
        Entry {
            kind: kind_label(&name, is_dir, attrs.link),
            size: if is_dir { None } else { Some(md.len()) },
            modified: md.modified().ok(),
            name,
            path,
            is_dir,
            attrs,
            link_target,
            folder: None,
            meta_loaded: true,
        }
    }

    /// Lightweight entry for a search hit; size and date are filled in when the row is shown.
    pub fn from_index(path: PathBuf, name: String, is_dir: bool, attrs: Attrs) -> Entry {
        let folder = path.parent().map(|p| p.display().to_string());
        Entry {
            kind: kind_label(&name, is_dir, attrs.link),
            name,
            path,
            is_dir,
            size: None,
            modified: None,
            attrs,
            link_target: None,
            folder,
            meta_loaded: false,
        }
    }

    pub fn load_meta(&mut self) {
        self.meta_loaded = true;
        if let Ok(md) = std::fs::symlink_metadata(&self.path) {
            self.modified = md.modified().ok();
            if !self.is_dir {
                self.size = Some(md.len());
            }
        }
    }

    pub fn extension(&self) -> Option<String> {
        if self.is_dir {
            return None;
        }
        Path::new(&self.name)
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
    }
}

pub fn read_folder(path: &Path) -> std::io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for de in std::fs::read_dir(path)? {
        let Ok(de) = de else { continue };
        // On Windows this comes straight from the directory scan, so it costs no extra calls.
        let Ok(md) = de.metadata() else { continue };
        let name = de.file_name().to_string_lossy().into_owned();
        out.push(Entry::from_meta(de.path(), name, &md));
    }
    Ok(out)
}

#[cfg(windows)]
pub fn attrs_of(_path: &Path, _name: &str, md: &Metadata) -> (Attrs, bool) {
    use std::os::windows::fs::MetadataExt;
    let a = md.file_attributes();
    let attrs = Attrs {
        readonly: a & 0x1 != 0,
        hidden: a & 0x2 != 0,
        system: a & 0x4 != 0,
        archive: a & 0x20 != 0,
        compressed: a & 0x800 != 0,
        link: a & 0x400 != 0,
    };
    (attrs, a & 0x10 != 0)
}

#[cfg(not(windows))]
pub fn attrs_of(path: &Path, name: &str, md: &Metadata) -> (Attrs, bool) {
    let link = md.file_type().is_symlink();
    let is_dir = if link {
        std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
    } else {
        md.is_dir()
    };
    let attrs = Attrs {
        hidden: name.starts_with('.'),
        readonly: md.permissions().readonly(),
        link,
        ..Default::default()
    };
    (attrs, is_dir)
}

pub fn kind_label(name: &str, is_dir: bool, link: bool) -> String {
    if is_dir {
        return if link {
            "Folder link".into()
        } else {
            "Folder".into()
        };
    }
    let ext = Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let known = match ext.as_str() {
        "" => return if link { "Link".into() } else { "File".into() },
        "txt" | "log" => "Text document",
        "md" => "Markdown",
        "pdf" => "PDF document",
        "doc" | "docx" => "Word document",
        "xls" | "xlsx" | "csv" => "Spreadsheet",
        "ppt" | "pptx" => "Presentation",
        "exe" => "Application",
        "msi" => "Installer",
        "dll" | "sys" => "System file",
        "lnk" => "Shortcut",
        "url" => "Internet shortcut",
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" => "Archive",
        "iso" | "img" => "Disc image",
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "heic" | "tif" | "tiff" | "raw"
        | "dng" | "cr2" | "nef" | "arw" => "Image",
        "svg" => "SVG image",
        "mp4" | "mov" | "mkv" | "avi" | "webm" | "wmv" => "Video",
        "mp3" | "wav" | "flac" | "m4a" | "ogg" | "aac" => "Audio",
        "html" | "htm" => "Web page",
        "json" | "toml" | "yaml" | "yml" | "ini" | "cfg" | "xml" => "Config file",
        "rs" | "py" | "go" | "js" | "ts" | "c" | "cpp" | "h" | "cs" | "java" | "lua" => {
            "Source file"
        }
        "bat" | "cmd" | "ps1" | "sh" => "Script",
        "ttf" | "otf" | "woff" | "woff2" => "Font",
        _ => return format!("{} file", ext.to_uppercase()),
    };
    known.to_string()
}

/// Folders first, then natural, case-insensitive name order (file2 before file10).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(c) = ai.peek().copied().filter(|c| c.is_ascii_digit()) {
                    na.push(c);
                    ai.next();
                }
                let mut nb = String::new();
                while let Some(c) = bi.peek().copied().filter(|c| c.is_ascii_digit()) {
                    nb.push(c);
                    bi.next();
                }
                let ta = na.trim_start_matches('0');
                let tb = nb.trim_start_matches('0');
                let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = x.to_lowercase().cmp(y.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                ai.next();
                bi.next();
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SortKey {
    Name,
    Modified,
    Kind,
    Size,
    Folder,
}

pub fn sort_entries(list: &[Entry], idx: &mut [usize], key: SortKey, asc: bool) {
    idx.sort_by(|&i, &j| {
        let (a, b) = (&list[i], &list[j]);
        let dirs = b.is_dir.cmp(&a.is_dir);
        if dirs != Ordering::Equal {
            return dirs;
        }
        let ord = match key {
            SortKey::Name => natural_cmp(&a.name, &b.name),
            SortKey::Modified => a.modified.cmp(&b.modified),
            SortKey::Kind => a.kind.cmp(&b.kind),
            SortKey::Size => a.size.cmp(&b.size),
            SortKey::Folder => a.folder.cmp(&b.folder),
        }
        .then_with(|| natural_cmp(&a.name, &b.name));
        if asc {
            ord
        } else {
            ord.reverse()
        }
    });
}

pub fn fmt_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if v >= 100.0 || u == 0 {
        format!("{:.0} {}", v.ceil(), UNITS[u])
    } else {
        format!("{:.1} {}", v, UNITS[u])
    }
}

pub fn fmt_count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn fmt_time(t: SystemTime) -> String {
    let dt: chrono::DateTime<chrono::Local> = t.into();
    dt.format("%-d %b %Y, %H:%M").to_string()
}

/// File type groups for the search filter.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Any,
    Folder,
    Document,
    Picture,
    Video,
    Music,
    Archive,
    App,
    Code,
}

impl Kind {
    pub const ALL: [Kind; 9] = [
        Kind::Any,
        Kind::Folder,
        Kind::Document,
        Kind::Picture,
        Kind::Video,
        Kind::Music,
        Kind::Archive,
        Kind::App,
        Kind::Code,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Any => "All types",
            Kind::Folder => "Folders",
            Kind::Document => "Documents",
            Kind::Picture => "Pictures",
            Kind::Video => "Videos",
            Kind::Music => "Music",
            Kind::Archive => "Archives",
            Kind::App => "Apps",
            Kind::Code => "Code",
        }
    }

    fn from_word(w: &str) -> Option<Kind> {
        Kind::ALL[1..].iter().copied().find(|k| {
            let l = k.label().to_lowercase();
            l == w || l.trim_end_matches('s') == w
        })
    }

    fn exts(self) -> &'static [&'static str] {
        match self {
            Kind::Document => &[
                "pdf", "doc", "docx", "odt", "rtf", "txt", "md", "xls", "xlsx", "ods", "csv",
                "ppt", "pptx", "odp", "epub", "pages", "numbers", "key",
            ],
            Kind::Picture => &[
                "jpg", "jpeg", "png", "gif", "bmp", "webp", "heic", "heif", "tif", "tiff", "svg",
                "ico", "raw", "dng", "cr2", "cr3", "nef", "arw", "orf", "rw2", "psd", "avif",
            ],
            Kind::Video => &[
                "mp4", "mov", "mkv", "avi", "webm", "wmv", "m4v", "flv", "mpg", "mpeg", "3gp",
            ],
            Kind::Music => &[
                "mp3", "wav", "flac", "m4a", "aac", "ogg", "opus", "wma", "aiff", "mid",
            ],
            Kind::Archive => &[
                "zip", "7z", "rar", "tar", "gz", "xz", "bz2", "zst", "iso", "img", "cab",
            ],
            Kind::App => &[
                "exe", "msi", "msix", "appx", "bat", "cmd", "ps1", "lnk", "com",
            ],
            Kind::Code => &[
                "rs", "py", "go", "js", "ts", "jsx", "tsx", "c", "h", "cpp", "hpp", "cs", "java",
                "kt", "swift", "lua", "rb", "php", "html", "css", "json", "toml", "yaml", "yml",
                "xml", "sql", "sh", "ipynb",
            ],
            Kind::Any | Kind::Folder => &[],
        }
    }

    fn matches(self, ext: &str, is_dir: bool) -> bool {
        match self {
            Kind::Any => true,
            Kind::Folder => is_dir,
            k => !is_dir && k.exts().contains(&ext),
        }
    }
}

/// A parsed search: plain words, plus `ext:pdf`, `*.pdf` and `type:picture` filters.
#[derive(Clone, Default)]
pub struct Query {
    pub terms: Vec<String>,
    pub exts: Vec<String>,
    pub kinds: Vec<Kind>,
}

impl Query {
    pub fn parse(text: &str, kind: Kind) -> Query {
        let mut q = Query::default();
        for word in text.to_lowercase().split_whitespace() {
            if let Some(e) = word
                .strip_prefix("ext:")
                .or_else(|| word.strip_prefix("*."))
            {
                q.exts.extend(
                    e.split(',')
                        .filter(|s| !s.is_empty())
                        .map(|s| s.trim_start_matches('.').to_string()),
                );
            } else if let Some(k) = word.strip_prefix("type:").and_then(Kind::from_word) {
                q.kinds.push(k);
            } else {
                q.terms.push(word.to_string());
            }
        }
        if kind != Kind::Any {
            q.kinds.push(kind);
        }
        q
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.exts.is_empty() && self.kinds.is_empty()
    }

    /// `name` must already be lowercase.
    pub fn matches(&self, name: &str, is_dir: bool) -> bool {
        let ext = if is_dir {
            ""
        } else {
            name.rsplit_once('.').map_or("", |(_, e)| e)
        };
        self.terms.iter().all(|t| name.contains(t.as_str()))
            && (self.exts.is_empty() || (!is_dir && self.exts.iter().any(|e| e == ext)))
            && self.kinds.iter().all(|k| k.matches(ext, is_dir))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_filters() {
        let q = Query::parse("tax *.pdf", Kind::Any);
        assert!(q.matches("tax return 2026.pdf", false));
        assert!(!q.matches("tax return 2026.docx", false));
        let q = Query::parse("", Kind::Picture);
        assert!(q.matches("img_2041.jpg", false));
        assert!(!q.matches("photos", true));
        assert!(Query::parse("type:folders", Kind::Any).matches("photos", true));
        assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
    }
}
