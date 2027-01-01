use std::path::{Path, PathBuf};

// ---------- Modèle ----------

#[derive(Clone)]
pub struct Node {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub is_dir: bool,
    pub modified: Option<std::time::SystemTime>,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub removed: bool,
    pub has_hidden: bool,
}

pub struct Tree {
    pub nodes: Vec<Node>,
    pub skipped: u64,
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["o", "Ko", "Mo", "Go", "To"];
    if bytes == 0 {
        return "0 o".into();
    }
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} o")
    } else {
        format!("{v:.2} {}", UNITS[i])
    }
}

// Couleurs de données : la couleur est la donnée (treemap), pas un token de thème.
pub const PALETTE: [u32; 12] = [
    0x7c6aeb, 0x2e9e8f, 0xdd6e43, 0x3b82f6, 0x8e44ad, 0xcf8c2e, 0x3f9c35, 0xc0392b, 0x177a8c,
    0x8a6d3b, 0x6a5acd, 0x2d8a6e,
];

pub fn category_of(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" => "Images",
        "mp4" | "mkv" | "avi" | "mov" | "webm" => "Vidéos",
        "mp3" | "wav" | "flac" | "ogg" => "Audio",
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" => "Archives",
        "pdf" | "doc" | "docx" | "txt" | "md" | "xls" | "xlsx" | "ppt" => "Documents",
        "rs" | "py" | "js" | "ts" | "c" | "cpp" | "h" | "html" | "css" | "json" | "toml" => "Code",
        _ => "Autre",
    }
}

pub fn color_for(path: &Path) -> gpui_kit::Hsla {
    const CATEGORIES: [&str; 7] = [
        "Images",
        "Vidéos",
        "Audio",
        "Archives",
        "Documents",
        "Code",
        "Autre",
    ];
    let idx = CATEGORIES
        .iter()
        .position(|c| *c == category_of(path))
        .unwrap_or(6);
    gpui_kit::rgb(PALETTE[idx]).into()
}

#[cfg(windows)]
pub fn is_reparse_point(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    std::fs::symlink_metadata(path)
        .map(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
        .unwrap_or(false)
}
#[cfg(not(windows))]
pub fn is_reparse_point(_path: &Path) -> bool {
    false
}

pub fn is_excluded(path: &Path, excluded: &[String]) -> bool {
    path.file_name().is_some_and(|n| {
        excluded
            .iter()
            .any(|e| e.eq_ignore_ascii_case(&n.to_string_lossy()))
    })
}

pub fn open_in_explorer(path: &Path, is_dir: bool) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("explorer");
        if is_dir {
            cmd.arg(path);
        } else {
            // raw_arg : explorer ne comprend pas l'echappement MSVCRT \" des guillemets.
            cmd.raw_arg(format!("/select,\"{}\"", path.display()));
        }
        let _ = cmd.spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open")
            .arg(if is_dir {
                path
            } else {
                path.parent().unwrap_or(path)
            })
            .spawn();
    }
}
