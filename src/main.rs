#![cfg_attr(windows, windows_subsystem = "windows")]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::base::{Disableable as _, Selectable as _};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::InteractiveElement as _;
use gpui_kit::{
    div, px, relative, size, AppContext as _, Bounds, Context, Entity, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, ParentElement as _, Render, SharedString, Styled as _, Task,
    TaskExt as _, Window, WindowBounds, WindowOptions,
};
use gpui_kit::{FontWeight, TitlebarOptions};

// ---------- Modèle ----------

#[derive(Clone)]
struct Node {
    name: String,
    path: PathBuf,
    size: u64,
    is_dir: bool,
    modified: Option<std::time::SystemTime>,
    parent: Option<usize>,
    children: Vec<usize>,
}

struct Tree {
    nodes: Vec<Node>,
    skipped: u64,
}

fn format_size(bytes: u64) -> String {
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
const PALETTE: [u32; 12] = [
    0x7c6aeb, 0x2e9e8f, 0xdd6e43, 0x3b82f6, 0x8e44ad, 0xcf8c2e, 0x3f9c35, 0xc0392b, 0x177a8c,
    0x8a6d3b, 0x6a5acd, 0x2d8a6e,
];

fn color_for(path: &Path) -> gpui_kit::Hsla {
    let mut h: u32 = 0;
    for b in path.as_os_str().as_encoded_bytes() {
        h = h.wrapping_mul(31).wrapping_add(*b as u32);
    }
    gpui_kit::rgb(PALETTE[(h % PALETTE.len() as u32) as usize]).into()
}

#[cfg(windows)]
fn is_reparse_point(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    std::fs::symlink_metadata(path)
        .map(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
        .unwrap_or(false)
}
#[cfg(not(windows))]
fn is_reparse_point(_path: &Path) -> bool {
    false
}

fn is_excluded(path: &Path, excluded: &[String]) -> bool {
    path.file_name().is_some_and(|n| {
        excluded
            .iter()
            .any(|e| e == &n.to_string_lossy().into_owned())
    })
}

fn open_in_explorer(path: &Path, is_dir: bool) {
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

// ---------- Scan ----------

enum ScanMsg {
    Progress { files: u64, bytes: u64 },
    Done(Result<Tree, String>),
    Cancelled,
}

struct Raw {
    path: PathBuf,
    is_dir: bool,
    size: u64,
    modified: Option<std::time::SystemTime>,
}

fn get_or_create(
    nodes: &mut Vec<Node>,
    by_path: &mut HashMap<PathBuf, usize>,
    path: &Path,
    is_dir: bool,
    size: u64,
    modified: Option<std::time::SystemTime>,
) -> usize {
    if let Some(&id) = by_path.get(path) {
        return id;
    }
    let parent_id = path.parent().and_then(|p| {
        if p.as_os_str().is_empty() {
            None
        } else {
            Some(get_or_create(nodes, by_path, p, true, 0, None))
        }
    });
    let id = nodes.len();
    nodes.push(Node {
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string()),
        path: path.to_path_buf(),
        size,
        is_dir,
        modified,
        parent: parent_id,
        children: Vec::new(),
    });
    if let Some(pid) = parent_id {
        nodes[pid].children.push(id);
    }
    by_path.insert(path.to_path_buf(), id);
    id
}

fn build_tree(
    root: &Path,
    excluded: &[String],
    cancel: Arc<AtomicBool>,
    tx: mpsc::Sender<ScanMsg>,
) -> Result<Tree, String> {
    let excluded_owned: Vec<String> = excluded.to_vec();
    let walker = jwalk::WalkDir::new(root)
        .follow_links(false)
        .sort(false)
        .process_read_dir(move |_depth, _path, _state, entries| {
            for e in entries.iter_mut().flatten() {
                if e.file_type().is_symlink()
                    || (e.file_type().is_dir()
                        && (is_excluded(&e.path(), &excluded_owned) || is_reparse_point(&e.path())))
                {
                    e.read_children = None;
                }
            }
        });

    let mut raw: Vec<Raw> = Vec::new();
    let mut files: u64 = 0;
    let mut bytes: u64 = 0;
    let mut skipped: u64 = 0;
    let mut since_progress = 0u32;

    for entry in walker {
        if cancel.load(Ordering::Relaxed) {
            return Err("__cancelled__".into());
        }
        let Ok(entry) = entry else {
            skipped += 1;
            continue;
        };
        if entry.depth() == 0
            || entry.file_type().is_symlink()
            || is_excluded(&entry.path(), excluded)
        {
            continue;
        }
        let path = entry.path();
        if entry.file_type().is_dir() {
            if is_reparse_point(&path) {
                continue;
            }
            raw.push(Raw {
                path,
                is_dir: true,
                size: 0,
                modified: None,
            });
        } else if entry.file_type().is_file() {
            let Ok(meta) = entry.metadata() else {
                skipped += 1;
                continue;
            };
            raw.push(Raw {
                path,
                is_dir: false,
                size: meta.len(),
                modified: meta.modified().ok(),
            });
            files += 1;
            bytes += meta.len();
            since_progress += 1;
            if since_progress >= 512 {
                since_progress = 0;
                let _ = tx.send(ScanMsg::Progress { files, bytes });
            }
        }
    }

    raw.sort_unstable_by_key(|r| r.path.components().count());
    let mut nodes: Vec<Node> = Vec::new();
    let mut by_path: HashMap<PathBuf, usize> = HashMap::new();
    nodes.push(Node {
        name: root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.display().to_string()),
        path: root.to_path_buf(),
        size: 0,
        is_dir: true,
        modified: None,
        parent: None,
        children: Vec::new(),
    });
    by_path.insert(root.to_path_buf(), 0);
    for r in raw {
        get_or_create(
            &mut nodes,
            &mut by_path,
            &r.path,
            r.is_dir,
            r.size,
            r.modified,
        );
    }
    for i in (0..nodes.len()).rev() {
        if nodes[i].is_dir {
            nodes[i].size = nodes[i].children.iter().map(|&c| nodes[c].size).sum();
        }
    }
    let _ = tx.send(ScanMsg::Progress { files, bytes });
    Ok(Tree { nodes, skipped })
}

fn start_scan(root: PathBuf, excluded: Vec<String>) -> (Receiver<ScanMsg>, Arc<AtomicBool>) {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_worker = cancel.clone();
    std::thread::spawn(
        move || match build_tree(&root, &excluded, cancel_worker, tx.clone()) {
            Ok(tree) => {
                let _ = tx.send(ScanMsg::Done(Ok(tree)));
            }
            Err(e) if e == "__cancelled__" => {
                let _ = tx.send(ScanMsg::Cancelled);
            }
            Err(e) => {
                let _ = tx.send(ScanMsg::Done(Err(e)));
            }
        },
    );
    (rx, cancel)
}

// ---------- Treemap (rectangles normalisés 0..1) ----------

#[derive(Clone, Copy)]
struct NRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

struct Cell {
    rect: NRect,
    node: usize,
}

fn layout_treemap(unit: NRect, mut items: Vec<(usize, u64)>, out: &mut Vec<Cell>) {
    items.retain(|&(_, s)| s > 0);
    items.sort_unstable_by_key(|item| std::cmp::Reverse(item.1));
    if items.is_empty() || unit.w <= 0.0 || unit.h <= 0.0 {
        return;
    }
    if items.len() == 1 {
        out.push(Cell {
            rect: unit,
            node: items[0].0,
        });
        return;
    }
    let total: u64 = items.iter().map(|&(_, s)| s).sum();
    if total == 0 {
        return;
    }
    let mut acc: u64 = 0;
    let mut split = 1usize;
    for (i, &(_, s)) in items.iter().enumerate() {
        acc += s;
        if acc * 2 >= total {
            split = i + 1;
            break;
        }
    }
    split = split.clamp(1, items.len() - 1);
    let (left, right) = items.split_at(split);
    let frac = left.iter().map(|&(_, s)| s).sum::<u64>() as f32 / total as f32;
    if unit.w >= unit.h {
        let w = unit.w * frac;
        layout_treemap(
            NRect {
                x: unit.x,
                y: unit.y,
                w,
                h: unit.h,
            },
            left.to_vec(),
            out,
        );
        layout_treemap(
            NRect {
                x: unit.x + w,
                y: unit.y,
                w: unit.w - w,
                h: unit.h,
            },
            right.to_vec(),
            out,
        );
    } else {
        let h = unit.h * frac;
        layout_treemap(
            NRect {
                x: unit.x,
                y: unit.y,
                w: unit.w,
                h,
            },
            left.to_vec(),
            out,
        );
        layout_treemap(
            NRect {
                x: unit.x,
                y: unit.y + h,
                w: unit.w,
                h: unit.h - h,
            },
            right.to_vec(),
            out,
        );
    }
}

// ---------- Export / import JSON ----------

#[derive(serde::Serialize, serde::Deserialize)]
struct NodeExport {
    name: String,
    path: String,
    size: u64,
    is_dir: bool,
    modified_unix: Option<i64>,
    children: Vec<NodeExport>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ScanExport {
    root: NodeExport,
}

fn to_export(tree: &Tree, id: usize) -> NodeExport {
    let n = &tree.nodes[id];
    NodeExport {
        name: n.name.clone(),
        path: n.path.display().to_string(),
        size: n.size,
        is_dir: n.is_dir,
        modified_unix: n
            .modified
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64),
        children: n.children.iter().map(|&c| to_export(tree, c)).collect(),
    }
}

fn export_json(tree: &Tree) -> String {
    serde_json::to_string(&ScanExport {
        root: to_export(tree, 0),
    })
    .unwrap_or_default()
}

fn parse_export(text: &str) -> Option<ScanExport> {
    serde_json::from_str(text).ok()
}

fn collect_export_sizes(node: &NodeExport, map: &mut std::collections::HashMap<String, u64>) {
    // Fichiers seulement : les dossiers sont des agregats, leurs deltas pollueraient la comparaison.
    if !node.is_dir {
        map.insert(node.path.clone(), node.size);
    }
    for child in &node.children {
        collect_export_sizes(child, map);
    }
}

fn collect_tree_sizes(tree: &Tree, map: &mut std::collections::HashMap<String, u64>) {
    for n in &tree.nodes {
        if !n.is_dir {
            map.insert(n.path.display().to_string(), n.size);
        }
    }
}

// ---------- Analyses pures ----------

fn top_files(tree: &Tree, limit: usize) -> Vec<usize> {
    let mut ids: Vec<usize> = tree
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| !n.is_dir && n.size > 0)
        .map(|(i, _)| i)
        .collect();
    ids.sort_unstable_by_key(|&i| std::cmp::Reverse(tree.nodes[i].size));
    ids.truncate(limit);
    ids
}

fn empty_dirs(tree: &Tree) -> Vec<usize> {
    tree.nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.is_dir && n.children.is_empty())
        .map(|(i, _)| i)
        .collect()
}

fn old_files(tree: &Tree, now: std::time::SystemTime, max_age_days: u64) -> Vec<usize> {
    let cutoff = now - std::time::Duration::from_secs(max_age_days * 86_400);
    tree.nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| !n.is_dir && n.modified.is_some_and(|m| m < cutoff))
        .map(|(i, _)| i)
        .collect()
}

fn category_of(path: &Path) -> &'static str {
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

fn breakdown(tree: &Tree) -> Vec<(&'static str, u64, usize)> {
    let mut acc: std::collections::HashMap<&'static str, (u64, usize)> =
        std::collections::HashMap::new();
    for n in &tree.nodes {
        if n.is_dir {
            continue;
        }
        let e = acc.entry(category_of(&n.path)).or_default();
        e.0 += n.size;
        e.1 += 1;
    }
    let mut out: Vec<_> = acc
        .into_iter()
        .map(|(k, (bytes, count))| (k, bytes, count))
        .collect();
    out.sort_unstable_by_key(|item| std::cmp::Reverse(item.1));
    out
}

fn fnv1a(path: &Path) -> Option<u64> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut buf = [0u8; 8192];
    loop {
        use std::io::Read;
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    Some(hash)
}

#[derive(Clone)]
struct DupGroup {
    size: u64,
    paths: Vec<PathBuf>,
}

fn find_duplicates(tree: &Tree) -> Vec<DupGroup> {
    let mut by_size: std::collections::HashMap<u64, Vec<PathBuf>> =
        std::collections::HashMap::new();
    for n in &tree.nodes {
        if !n.is_dir && n.size > 0 {
            by_size.entry(n.size).or_default().push(n.path.clone());
        }
    }
    let mut out = Vec::new();
    for (size, paths) in by_size {
        if paths.len() < 2 {
            continue;
        }
        let mut by_hash: std::collections::HashMap<u64, Vec<PathBuf>> =
            std::collections::HashMap::new();
        for p in paths {
            if let Some(h) = fnv1a(&p) {
                by_hash.entry(h).or_default().push(p);
            }
        }
        for mut group in by_hash.into_values() {
            if group.len() > 1 {
                group.sort(); // Garder le premier chemin trie : deterministe entre scans.
                out.push(DupGroup { size, paths: group });
            }
        }
    }
    out.sort_unstable_by_key(|g| std::cmp::Reverse(g.size));
    out
}

fn parse_version(tag: &str) -> Option<(u64, u64, u64)> {
    let t = tag.strip_prefix('v').unwrap_or(tag);
    let mut parts = t.split('.');
    Some((
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ))
}

fn parse_latest_tag(text: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Latest {
        tag_name: String,
    }
    serde_json::from_str::<Latest>(text)
        .ok()
        .map(|l| l.tag_name)
}

fn check_latest_version() -> Option<String> {
    let mut cmd = std::process::Command::new("curl");
    cmd.args([
        "-s",
        "--max-time",
        "10",
        "https://api.github.com/repos/FewFred/Space/releases/latest",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().ok()?;
    parse_latest_tag(&String::from_utf8_lossy(&out.stdout))
}

// ---------- Historique persistant ----------

fn history_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        PathBuf::from(appdata)
            .join("space-analyzer")
            .join("history.json")
    } else {
        PathBuf::from("history.json")
    }
}

fn load_history() -> Vec<PathBuf> {
    std::fs::read_to_string(history_path())
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

fn save_history(history: &[PathBuf]) {
    let path = history_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let names: Vec<String> = history.iter().map(|p| p.display().to_string()).collect();
    if let Ok(json) = serde_json::to_string(&names) {
        let _ = std::fs::write(path, json);
    }
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Settings {
    dark: bool,
    sort: String,
    // None = jamais défini (défaut historique). Some(vec![]) = liste volontairement vide.
    exclusions: Option<Vec<String>>,
}

fn settings_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        PathBuf::from(appdata)
            .join("space-analyzer")
            .join("settings.json")
    } else {
        PathBuf::from("settings.json")
    }
}

fn load_settings() -> Settings {
    std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_settings(s: &Settings) {
    let path = settings_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(s) {
        let _ = std::fs::write(path, json);
    }
}

// ---------- Vue ----------

enum DialogKind {
    Folder,
    Save,
    Open,
}

enum DialogMsg {
    Folder(Option<PathBuf>),
    Save(Option<PathBuf>),
    Open(Option<PathBuf>),
}

#[derive(Clone, Copy, PartialEq)]
enum ListMode {
    Children,
    TopFiles,
    EmptyDirs,
    OldFiles,
    Duplicates,
    Compare,
}

#[derive(Clone)]
struct ContextMenu {
    path: PathBuf,
    is_dir: bool,
    x: f32,
    y: f32,
}

#[derive(Clone, Copy, PartialEq)]
enum SortMode {
    SizeDesc,
    NameAsc,
    SizeAsc,
}

impl SortMode {
    fn next(self) -> Self {
        match self {
            Self::SizeDesc => Self::NameAsc,
            Self::NameAsc => Self::SizeAsc,
            Self::SizeAsc => Self::SizeDesc,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::SizeDesc => "Tri : taille décroissante",
            Self::NameAsc => "Tri : nom A-Z",
            Self::SizeAsc => "Tri : taille croissante",
        }
    }
}

struct App {
    target: Entity<InputState>,
    filter: Entity<InputState>,
    exclusions: Entity<InputState>,
    sort_mode: SortMode,
    dark: bool,
    mode: ListMode,
    duplicates: Vec<DupGroup>,
    compare: Vec<(String, i64)>,
    context_menu: Option<ContextMenu>,
    pending_dup_delete: bool,
    selected: Option<usize>,
    history: Vec<PathBuf>,
    rx: Option<Receiver<ScanMsg>>,
    dialog_rx: Option<Receiver<DialogMsg>>,
    pending_target: Option<String>,
    cancel: Option<Arc<AtomicBool>>,
    scanning: bool,
    progress_files: u64,
    progress_bytes: u64,
    elapsed: Option<Instant>,
    tree: Option<Tree>,
    view_root: usize,
    status: SharedString,
    _poll: Task<()>,
    _subscriptions: Vec<gpui_kit::Subscription>,
}

impl App {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let target = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Dossier à analyser")
                .default_value(
                    std::env::current_dir()
                        .unwrap_or_default()
                        .display()
                        .to_string(),
                )
        });
        let settings = load_settings();
        let sort_mode = match settings.sort.as_str() {
            "name" => SortMode::NameAsc,
            "asc" => SortMode::SizeAsc,
            _ => SortMode::SizeDesc,
        };
        let exclusions_default = match settings.exclusions {
            Some(list) => list.join(","),
            None => "node_modules,.git,target".to_string(),
        };
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filtrer par nom..."));
        let exclusions = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Exclusions séparées par des virgules")
                .default_value(exclusions_default)
        });
        let subscription =
            cx.subscribe_in(&target, window, |this, _state, event, _, cx| match event {
                InputEvent::Change => {
                    this.status = SharedString::default();
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.start(cx);
                }
                _ => {}
            });
        let poll = cx.spawn(async move |this, cx: &mut gpui_kit::AsyncApp| loop {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            let changed = this
                .update(cx, |this, _cx| this.poll_scan())
                .unwrap_or(false)
                || this
                    .update(cx, |this, cx| this.poll_dialog(cx))
                    .unwrap_or(false);
            if changed {
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        });
        Self {
            target,
            filter,
            exclusions,
            sort_mode,
            dark: settings.dark,
            mode: ListMode::Children,
            duplicates: Vec::new(),
            compare: Vec::new(),
            context_menu: None,
            pending_dup_delete: false,
            selected: None,
            history: load_history(),
            rx: None,
            dialog_rx: None,
            pending_target: None,
            cancel: None,
            scanning: false,
            progress_files: 0,
            progress_bytes: 0,
            elapsed: None,
            tree: None,
            view_root: 0,
            status: SharedString::default(),
            _poll: poll,
            _subscriptions: vec![subscription],
        }
    }

    fn set_view_root(&mut self, id: usize) {
        self.view_root = id;
        self.context_menu = None;
    }

    fn persist_settings(&mut self, cx: &Context<Self>) {
        let exclusions: Vec<String> = self
            .exclusions
            .read(cx)
            .value()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        save_settings(&Settings {
            dark: self.dark,
            sort: match self.sort_mode {
                SortMode::SizeDesc => "desc".into(),
                SortMode::NameAsc => "name".into(),
                SortMode::SizeAsc => "asc".into(),
            },
            exclusions: Some(exclusions),
        });
    }

    fn pick_dialog(&mut self, kind: DialogKind) {
        if self.dialog_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.dialog_rx = Some(rx);
        std::thread::spawn(move || {
            let msg = match kind {
                DialogKind::Folder => DialogMsg::Folder(rfd::FileDialog::new().pick_folder()),
                DialogKind::Save => DialogMsg::Save(
                    rfd::FileDialog::new()
                        .set_file_name("scan.json")
                        .save_file(),
                ),
                DialogKind::Open => DialogMsg::Open(rfd::FileDialog::new().pick_file()),
            };
            let _ = tx.send(msg);
        });
    }

    fn poll_dialog(&mut self, _cx: &mut Context<Self>) -> bool {
        let Some(rx) = self.dialog_rx.take() else {
            return false;
        };
        let Ok(msg) = rx.try_recv() else {
            self.dialog_rx = Some(rx);
            return false;
        };
        match msg {
            DialogMsg::Folder(Some(p)) => {
                // Appliqué dans Render (set_value exige &mut Window).
                self.pending_target = Some(p.display().to_string());
            }
            DialogMsg::Save(Some(dest)) => {
                if let Some(tree) = &self.tree {
                    match std::fs::write(&dest, export_json(tree)) {
                        Ok(()) => {
                            self.status = format!("Exporté : {}", dest.display()).into();
                        }
                        Err(e) => {
                            self.status = format!("Export impossible : {e}").into();
                        }
                    }
                }
            }
            DialogMsg::Open(Some(file)) => {
                self.load_compare(&file);
            }
            _ => {}
        }
        true
    }

    fn load_compare(&mut self, file: &Path) {
        let Some(tree) = &self.tree else { return };
        let Ok(text) = std::fs::read_to_string(file) else {
            self.status = "Lecture impossible.".into();
            return;
        };
        let Some(old) = parse_export(&text) else {
            self.status = "Fichier de scan invalide.".into();
            return;
        };
        let mut old_sizes = std::collections::HashMap::new();
        collect_export_sizes(&old.root, &mut old_sizes);
        let mut new_sizes = std::collections::HashMap::new();
        collect_tree_sizes(tree, &mut new_sizes);
        let mut rows: Vec<(String, i64)> = Vec::new();
        for (path, size) in &new_sizes {
            match old_sizes.get(path) {
                Some(prev) if *prev != *size => {
                    rows.push((path.clone(), *size as i64 - *prev as i64));
                }
                None => rows.push((path.clone(), *size as i64)),
                _ => {}
            }
        }
        for (path, size) in &old_sizes {
            if !new_sizes.contains_key(path) {
                rows.push((path.clone(), -(*size as i64)));
            }
        }
        rows.sort_unstable_by_key(|r| std::cmp::Reverse(r.1.abs()));
        rows.truncate(100);
        self.compare = rows;
        self.status = "Comparaison chargée.".into();
    }

    fn poll_scan(&mut self) -> bool {
        let Some(rx) = self.rx.take() else {
            return false;
        };
        let msgs: Vec<ScanMsg> = rx.try_iter().collect();
        if msgs.is_empty() {
            self.rx = Some(rx);
            return false;
        }
        let mut changed = false;
        for msg in msgs {
            changed = true;
            match msg {
                ScanMsg::Progress { files, bytes } => {
                    self.progress_files = files;
                    self.progress_bytes = bytes;
                }
                ScanMsg::Done(Ok(tree)) => {
                    self.status = if tree.skipped > 0 {
                        format!("Scan terminé. {} entrées illisibles.", tree.skipped).into()
                    } else {
                        "Scan terminé.".into()
                    };
                    self.tree = Some(tree);
                    self.view_root = 0;
                    self.context_menu = None;
                    self.mode = ListMode::Children;
                    self.duplicates.clear();
                    self.compare.clear();
                    self.scanning = false;
                    self.rx = None;
                    self.cancel = None;
                }
                ScanMsg::Done(Err(e)) => {
                    self.scanning = false;
                    self.rx = None;
                    self.cancel = None;
                    self.status = format!("Erreur : {e}").into();
                }
                ScanMsg::Cancelled => {
                    self.scanning = false;
                    self.rx = None;
                    self.cancel = None;
                    self.status = "Scan annulé.".into();
                }
            }
        }
        if self.scanning {
            self.rx = Some(rx);
        }
        changed
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.scanning {
            return;
        }
        if let Some(c) = &self.cancel {
            c.store(true, Ordering::Relaxed);
        }
        self.pending_dup_delete = false;
        self.persist_settings(cx);
        let path_str = self.target.read(cx).value().to_string();
        let path = PathBuf::from(path_str.trim());
        if !path.is_dir() {
            self.status = "Dossier invalide.".into();
            cx.notify();
            return;
        }
        self.history.retain(|h| h != &path);
        self.history.insert(0, path.clone());
        self.history.truncate(5);
        save_history(&self.history);
        self.context_menu = None;
        let excluded: Vec<String> = self
            .exclusions
            .read(cx)
            .value()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let (rx, cancel) = start_scan(path, excluded);
        self.rx = Some(rx);
        self.cancel = Some(cancel);
        self.scanning = true;
        self.progress_files = 0;
        self.progress_bytes = 0;
        self.elapsed = Some(Instant::now());
        self.tree = None;
        self.view_root = 0;
        self.status = "Scan en cours...".into();
        cx.notify();
    }

    fn breadcrumb(&self) -> Vec<usize> {
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        let mut chain = Vec::new();
        let mut id = Some(self.view_root);
        while let Some(i) = id {
            chain.push(i);
            id = tree.nodes[i].parent;
        }
        chain.reverse();
        chain
    }

    fn render_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_3()
            .items_center()
            .p_4()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child("Dossier :")
            .child(Input::new(&self.target).flex_1().min_w_0())
            .child(
                Button::new("browse")
                    .label("Parcourir…")
                    .on_click(cx.listener(|this, _, _, _cx| {
                        this.pick_dialog(DialogKind::Folder);
                    })),
            )
            .child(
                Button::new("scan")
                    .primary()
                    .label("Scanner")
                    .disabled(self.scanning)
                    .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
            )
            .when(self.scanning, |el| {
                el.child(Button::new("cancel").label("Annuler").on_click(cx.listener(
                    |this, _, _, _| {
                        if let Some(c) = &this.cancel {
                            c.store(true, Ordering::Relaxed);
                        }
                    },
                )))
                .child(format!(
                    "{} fichiers, {}",
                    self.progress_files,
                    format_size(self.progress_bytes)
                ))
                .when_some(self.elapsed, |el, t0| {
                    el.child(format!("{:.1} s", t0.elapsed().as_secs_f32()))
                })
            })
            .when(self.tree.is_some(), |el| {
                el.child(
                    Button::new("export")
                        .label("Exporter")
                        .on_click(cx.listener(|this, _, _, _cx| {
                            this.pick_dialog(DialogKind::Save);
                        })),
                )
            })
            .child(
                Button::new("theme")
                    .label(if self.dark {
                        "Thème clair"
                    } else {
                        "Thème sombre"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dark = !this.dark;
                        apply_theme(cx, this.dark);
                        this.persist_settings(cx);
                        cx.notify();
                    })))
            .child(
                Button::new("update")
                    .label("Màj")
                    .on_click(cx.listener(|this, _, _, cx| {
                        match check_latest_version() {
                            Some(tag) => {
                                let latest = parse_version(&tag);
                                let current = parse_version(env!("CARGO_PKG_VERSION"));
                                this.status = if latest > current {
                                    format!("Version {tag} disponible : https://github.com/FewFred/Space/releases/tag/{tag}").into()
                                } else {
                                    format!("Version à jour ({tag}).").into()
                                };
                            }
                            None => {
                                this.status = "Vérification impossible (réseau ?).".into();
                            }
                        }
                        cx.notify();
                    })),
            )
            .when(!self.status.is_empty(), |el| {
                el.child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(self.status.clone()),
                )
            })
    }

    fn render_history(&mut self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.history.is_empty() {
            return None;
        }
        let mut row = h_flex()
            .gap_2()
            .items_center()
            .px_4()
            .py_2()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .text_color(cx.theme().muted_foreground)
            .child("Récents :");
        for (idx, h) in self.history.clone().into_iter().enumerate() {
            let label = h
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| h.display().to_string());
            row = row.child(Button::new(("history", idx)).ghost().label(label).on_click(
                cx.listener(move |this, _, window, cx| {
                    let value = h.display().to_string();
                    this.target.update(cx, |state, input_cx| {
                        state.set_value(value, window, input_cx);
                    });
                    cx.notify();
                }),
            ));
        }
        Some(row)
    }

    fn visible_rows(&self, cx: &Context<Self>) -> Vec<usize> {
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        match self.mode {
            ListMode::Children => {
                if self.view_root >= tree.nodes.len() {
                    return Vec::new();
                }
                let query = self.filter.read(cx).value().to_lowercase();
                let mut rows: Vec<usize> = tree.nodes[self.view_root]
                    .children
                    .iter()
                    .copied()
                    .filter(|&id| {
                        query.is_empty() || tree.nodes[id].name.to_lowercase().contains(&query)
                    })
                    .collect();
                match self.sort_mode {
                    SortMode::SizeDesc => {
                        rows.sort_unstable_by_key(|&id| std::cmp::Reverse(tree.nodes[id].size))
                    }
                    SortMode::SizeAsc => rows.sort_unstable_by_key(|&id| tree.nodes[id].size),
                    SortMode::NameAsc => {
                        rows.sort_unstable_by_key(|&id| tree.nodes[id].name.clone())
                    }
                }
                rows
            }
            ListMode::TopFiles => top_files(tree, 50),
            ListMode::EmptyDirs => empty_dirs(tree),
            ListMode::OldFiles => old_files(tree, std::time::SystemTime::now(), 180),
            ListMode::Duplicates | ListMode::Compare => Vec::new(),
        }
    }

    fn render_breakdown(&mut self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let Some(tree) = &self.tree else {
            return None;
        };
        let total = tree.nodes[0].size.max(1);
        let mut row = h_flex()
            .gap_3()
            .items_center()
            .px_4()
            .py_2()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .text_color(cx.theme().muted_foreground);
        for (label, bytes, count) in breakdown(tree) {
            let pct = 100.0 * bytes as f32 / total as f32;
            row = row.child(format!(
                "{label} : {} ({count}, {pct:.1} %)",
                format_size(bytes)
            ));
        }
        Some(row)
    }

    fn render_exclusions(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_2()
            .items_center()
            .px_4()
            .py_2()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .text_color(cx.theme().muted_foreground)
            .child("Exclusions :")
            .child(Input::new(&self.exclusions).flex_1().min_w_0())
    }

    fn render_context_menu(&mut self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let menu = self.context_menu.clone()?;
        let path = menu.path.clone();
        let open_path = path.clone();
        let trash_path = path.clone();
        let is_dir = menu.is_dir;
        let menu_el = v_flex()
            .absolute()
            .left(px(menu.x))
            .top(px(menu.y))
            .min_w(px(220.))
            .p_2()
            .gap_1()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().group_box)
            .text_color(cx.theme().foreground)
            .child(
                Button::new("ctx-open")
                    .ghost()
                    .label("Ouvrir dans l'Explorateur")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        open_in_explorer(&open_path, is_dir);
                        this.context_menu = None;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("ctx-trash")
                    .ghost()
                    .label("Envoyer à la corbeille")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        match trash::delete(&trash_path) {
                            Ok(()) => {
                                this.status =
                                    format!("Envoyé à la corbeille : {}", trash_path.display())
                                        .into();
                            }
                            Err(e) => {
                                this.status = format!("Suppression impossible : {e}").into();
                            }
                        }
                        this.context_menu = None;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("ctx-cancel")
                    .ghost()
                    .label("Annuler")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.context_menu = None;
                        cx.notify();
                    })),
            );
        Some(menu_el)
    }

    fn render_list(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(tree) = &self.tree else {
            return v_flex()
                .w(px(360.))
                .flex_shrink_0()
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().group_box)
                .text_color(cx.theme().foreground)
                .p_4()
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_sm()
                        .child("Contenu (taille décroissante)"),
                )
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child("Aucun scan."),
                );
        };
        if self.view_root >= tree.nodes.len() {
            return v_flex().w(px(360.)).flex_shrink_0();
        }
        let total = tree.nodes[self.view_root].size.max(1);
        let mut header = v_flex().gap_1();
        let mut idx = 0usize;
        for modes in [
            [
                (ListMode::Children, "Enfants"),
                (ListMode::TopFiles, "Top 50"),
                (ListMode::EmptyDirs, "Vides"),
            ],
            [
                (ListMode::OldFiles, "Anciens"),
                (ListMode::Duplicates, "Doublons"),
                (ListMode::Compare, "Comparaison"),
            ],
        ] {
            let mut row = h_flex().gap_1().items_center();
            for (mode, label) in modes {
                let id = idx;
                idx += 1;
                row = row.child(
                    Button::new(("mode", id))
                        .ghost()
                        .selected(self.mode == mode)
                        .label(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if mode == ListMode::Duplicates {
                                if let Some(tree) = &this.tree {
                                    this.duplicates = find_duplicates(tree);
                                }
                            }
                            this.mode = mode;
                            this.selected = None;
                            cx.notify();
                        })),
                );
            }
            header = header.child(row);
        }
        let mut list = v_flex()
            .w(px(360.))
            .flex_shrink_0()
            .min_h_0()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().group_box)
            .text_color(cx.theme().foreground)
            .p_4()
            .gap_1()
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_sm()
                    .child("Contenu"),
            )
            .child(header);
        if self.mode == ListMode::Children {
            list = list
                .child(
                    Button::new("sort")
                        .ghost()
                        .label(self.sort_mode.label())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sort_mode = this.sort_mode.next();
                            this.persist_settings(cx);
                            cx.notify();
                        })),
                )
                .child(Input::new(&self.filter));
        }
        if self.mode == ListMode::Compare {
            list = list.child(
                Button::new("compare-pick")
                    .label("Charger un scan JSON")
                    .on_click(cx.listener(|this, _, _, _cx| {
                        this.pick_dialog(DialogKind::Open);
                    })),
            );
        }
        let mut body = v_flex().gap_1().min_h_0();
        match self.mode {
            ListMode::Duplicates => {
                if self.duplicates.is_empty() {
                    body = body.child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child("Aucun doublon (ou mode non calculé)."),
                    );
                } else {
                    if self.pending_dup_delete {
                        body = body.child(
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child("Clic à nouveau pour envoyer les doublons à la corbeille."),
                        );
                    }
                    body = body.child(
                        Button::new("dup-trash")
                            .label(if self.pending_dup_delete {
                                "Confirmer la corbeille"
                            } else {
                                "Corbeille : garder 1 exemplaire"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.pending_dup_delete {
                                    let victims: Vec<&Path> = this
                                        .duplicates
                                        .iter()
                                        .flat_map(|g| g.paths.iter().skip(1).map(|p| p.as_path()))
                                        .collect();
                                    let failed =
                                        trash::delete_all(victims).err().map(|e| e.to_string());
                                    this.duplicates.clear();
                                    this.pending_dup_delete = false;
                                    this.status = match failed {
                                        Some(e) => format!("Corbeille partielle : {e}").into(),
                                        None => "Doublons envoyés à la corbeille.".into(),
                                    };
                                } else {
                                    this.pending_dup_delete = true;
                                }
                                cx.notify();
                            })),
                    );
                    for group in &self.duplicates {
                        let label = format!(
                            "{} × {}  {} ({} copies)",
                            group.paths.len(),
                            group.paths[0]
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                            format_size(group.size),
                            group.paths.len()
                        );
                        body = body.child(div().child(label));
                    }
                }
            }
            ListMode::Compare => {
                if self.compare.is_empty() {
                    body = body.child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child("Chargez un export JSON."),
                    );
                }
                for (path, delta) in &self.compare {
                    let sign = if *delta > 0 { "+" } else { "" };
                    body = body.child(div().child(format!(
                        "{path}  ({sign}{})",
                        format_size(delta.unsigned_abs())
                    )));
                }
            }
            _ => {
                for id in self.visible_rows(cx) {
                    let n = &tree.nodes[id];
                    let pct = 100.0 * n.size as f32 / total as f32;
                    let label = format!(
                        "{} {}  {}  ({:.1} %)",
                        if n.is_dir { "Dossier" } else { "Fichier" },
                        n.name,
                        format_size(n.size),
                        pct
                    );
                    let is_dir = n.is_dir && !n.children.is_empty();
                    body = body.child(
                        Button::new(("row", id))
                            .ghost()
                            .selected(self.selected == Some(id))
                            .label(label)
                            .when(is_dir, |b| {
                                b.on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_view_root(id);
                                    cx.notify();
                                }))
                            }),
                    );
                }
            }
        }
        list.child(div().overflow_y_scrollbar().flex_1().min_h_0().child(body))
    }

    fn render_content(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(tree) = &self.tree else {
            return v_flex().flex_1().min_w_0().min_h_0().p_4().child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child("Aucun résultat. Lancez un scan."),
            );
        };
        if self.view_root >= tree.nodes.len() {
            self.view_root = 0;
        }
        let root = &tree.nodes[self.view_root];
        let children: Vec<(usize, u64)> = root
            .children
            .iter()
            .map(|&c| (c, tree.nodes[c].size))
            .collect();
        let mut crumbs = h_flex().gap_1().items_center();
        for id in self.breadcrumb() {
            let name = tree.nodes[id].name.clone();
            crumbs = crumbs
                .child(
                    Button::new(("crumb", id))
                        .ghost()
                        .label(name)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_view_root(id);
                            cx.notify();
                        })),
                )
                .child(">");
        }
        if children.is_empty() {
            return v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .p_4()
                .gap_2()
                .child(crumbs)
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child("Dossier vide."),
                );
        }
        let mut cells = Vec::new();
        layout_treemap(
            NRect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            children,
            &mut cells,
        );
        let mut map = div().relative().flex_1().min_h_0().min_w_0();
        for cell in cells {
            let node = &tree.nodes[cell.node];
            let r = cell.rect;
            let show_label = r.w > 0.08 && r.h > 0.04;
            let is_dir = node.is_dir && !node.children.is_empty();
            let id = cell.node;
            let path = node.path.clone();
            let node_is_dir = node.is_dir;
            map = map.child(
                div()
                    .id(("cell", id))
                    .absolute()
                    .left(relative(r.x))
                    .top(relative(r.y))
                    .w(relative(r.w))
                    .h(relative(r.h))
                    .bg(color_for(&path))
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded(px(4.))
                    .text_color(gpui_kit::rgb(0xffffffff))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                            if is_dir {
                                this.set_view_root(id);
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                            this.context_menu = Some(ContextMenu {
                                path: path.clone(),
                                is_dir: node_is_dir,
                                x: f32::from(event.position.x),
                                y: f32::from(event.position.y),
                            });
                            cx.notify();
                        }),
                    )
                    .when(show_label, |el| {
                        el.child(
                            div()
                                .p_1()
                                .child(node.name.clone())
                                .when(r.h > 0.08, |el| el.child(format_size(node.size))),
                        )
                    }),
            );
        }
        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p_4()
            .gap_2()
            .child(crumbs)
            .child(map)
    }
}

impl Render for App {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(value) = self.pending_target.take() {
            self.target.update(cx, |state, input_cx| {
                state.set_value(value, window, input_cx);
            });
        }
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                if event.keystroke.key == "escape" {
                    if this.context_menu.is_some() {
                        this.context_menu = None;
                        cx.notify();
                    } else if let Some(tree) = &this.tree {
                        if let Some(parent) = tree.nodes[this.view_root].parent {
                            this.set_view_root(parent);
                            cx.notify();
                        }
                    }
                } else if event.keystroke.key == "arrowdown" || event.keystroke.key == "arrowup" {
                    let rows = this.visible_rows(cx);
                    if !rows.is_empty() {
                        let next = match this
                            .selected
                            .and_then(|id| rows.iter().position(|&r| r == id))
                        {
                            Some(cur) => {
                                if event.keystroke.key == "arrowdown" {
                                    (cur + 1).min(rows.len() - 1)
                                } else {
                                    cur.saturating_sub(1)
                                }
                            }
                            None => {
                                if event.keystroke.key == "arrowdown" {
                                    0
                                } else {
                                    rows.len() - 1
                                }
                            }
                        };
                        this.selected = Some(rows[next]);
                        cx.notify();
                    }
                } else if event.keystroke.key == "enter" {
                    if let Some(Some(id)) = this.selected.map(|sel| {
                        let tree = this.tree.as_ref()?;
                        if tree.nodes[sel].is_dir && !tree.nodes[sel].children.is_empty() {
                            Some(sel)
                        } else {
                            None
                        }
                    }) {
                        this.set_view_root(id);
                        cx.notify();
                    }
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.context_menu.is_some() {
                        this.context_menu = None;
                        cx.notify();
                    }
                }),
            )
            .child(self.render_toolbar(cx))
            .when_some(self.render_history(cx), |el, row| el.child(row))
            .child(self.render_exclusions(cx))
            .when_some(self.render_breakdown(cx), |el, row| el.child(row))
            .child(
                h_flex()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_list(cx))
                    .child(self.render_content(cx)),
            )
            .when_some(self.render_context_menu(cx), |el, menu| el.child(menu))
    }
}

fn c(hex: u32) -> gpui_kit::Hsla {
    gpui_kit::rgb(hex).into()
}

fn apply_theme(cx: &mut gpui_kit::App, dark: bool) {
    Theme::update(cx, |theme| {
        if dark {
            theme.mode = ThemeMode::Dark;
            theme.colors.accent = c(0x333333);
            theme.colors.accent_foreground = c(0xe8e6e3);
            theme.colors.secondary = c(0x2a2a2a);
            theme.colors.secondary_foreground = c(0xe8e6e3);
            theme.colors.background = c(0x1a1a1a);
            theme.colors.foreground = c(0xe8e6e3);
            theme.colors.muted = c(0x242424);
            theme.colors.group_box = c(0x222222);
            theme.colors.muted_foreground = c(0xb0b0ae);
            theme.colors.button = c(0x2a2a2a);
            theme.colors.button_foreground = c(0xe8e6e3);
            theme.colors.button_hover = c(0x3a3a3a);
            theme.colors.button_active = c(0x3a3a3a);
            theme.colors.border = c(0x333333);
            theme.colors.primary = c(0xe8e6e3);
            theme.colors.primary_hover = c(0xcccccc);
            theme.colors.primary_foreground = c(0x111111);
        } else {
            theme.mode = ThemeMode::Light;
            theme.colors.accent = c(0xeaeaea);
            theme.colors.accent_foreground = c(0x2f3437);
            theme.colors.secondary = c(0xf1efec);
            theme.colors.secondary_foreground = c(0x2f3437);
            theme.colors.background = c(0xf7f6f3);
            theme.colors.foreground = c(0x2f3437);
            theme.colors.muted = c(0xf9f9f8);
            theme.colors.group_box = c(0xffffff);
            theme.colors.muted_foreground = c(0x787774);
            theme.colors.button = c(0xffffff);
            theme.colors.button_foreground = c(0x2f3437);
            theme.colors.button_hover = c(0xf1efec);
            theme.colors.button_active = c(0xe9e6e1);
            theme.colors.border = c(0xeaeaea);
            theme.colors.primary = c(0x111111);
            theme.colors.primary_hover = c(0x333333);
            theme.colors.primary_foreground = c(0xffffff);
        }
    });
}

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            // Thème warm monochrome (minimalist) : fond bone, texte charbon,
            // hairlines, CTA noir. Passé par les tokens, pas de hex en vue.
            apply_theme(cx, load_settings().dark);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        size(px(1280.), px(800.)),
                    ))),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Analyseur d'espace disque".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| App::new(window, cx)),
            )
            .detach_and_log_err(cx);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_size_units() {
        assert_eq!(format_size(0), "0 o");
        assert_eq!(format_size(512), "512 o");
        assert_eq!(format_size(1024), "1.00 Ko");
        assert!(format_size(1536 * 1024).starts_with("1.50 Mo"));
        assert!(format_size(2 * 1024 * 1024 * 1024).starts_with("2.00 Go"));
    }

    #[test]
    fn treemap_covers_unit_and_keeps_all() {
        let mut cells = Vec::new();
        layout_treemap(
            NRect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            vec![(1, 60), (2, 30), (3, 10)],
            &mut cells,
        );
        assert_eq!(cells.len(), 3);
        let area: f32 = cells.iter().map(|c| c.rect.w * c.rect.h).sum();
        assert!((area - 1.0).abs() < 1e-6, "area = {area}");
    }

    #[test]
    fn treemap_single_child_fills_unit() {
        let mut cells = Vec::new();
        layout_treemap(
            NRect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            vec![(7, 42)],
            &mut cells,
        );
        assert_eq!(cells.len(), 1);
        assert_eq!(cells[0].node, 7);
        assert!((cells[0].rect.w - 1.0).abs() < 1e-6);
    }

    #[test]
    fn treemap_equal_sizes_cover_unit() {
        let mut cells = Vec::new();
        layout_treemap(
            NRect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            vec![(1, 10), (2, 10), (3, 10), (4, 10)],
            &mut cells,
        );
        assert_eq!(cells.len(), 4);
        let area: f32 = cells.iter().map(|c| c.rect.w * c.rect.h).sum();
        assert!((area - 1.0).abs() < 1e-6, "area = {area}");
    }

    #[test]
    fn build_tree_skips_excluded_dirs() {
        let dir = std::env::temp_dir().join(format!("space-test-excl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("node_modules")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join("node_modules").join("big.bin"), vec![0u8; 999]).unwrap();
        std::fs::write(dir.join("keep.bin"), vec![0u8; 10]).unwrap();
        let (tx, _rx) = mpsc::channel();
        let tree = build_tree(
            &dir,
            &[
                "node_modules".to_string(),
                ".git".to_string(),
                "target".to_string(),
            ],
            Arc::new(AtomicBool::new(false)),
            tx,
        )
        .unwrap();
        assert_eq!(tree.nodes[0].size, 10);
        assert!(tree.nodes.iter().all(|n| !is_excluded(
            &n.path,
            &[
                "node_modules".to_string(),
                ".git".to_string(),
                "target".to_string()
            ]
        )));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_tree_cancelled_returns_error() {
        let dir = std::env::temp_dir().join(format!("space-test-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cancel = Arc::new(AtomicBool::new(true));
        let (tx, _rx) = mpsc::channel();
        assert!(build_tree(&dir, &[], cancel, tx).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_export_escapes_and_nests() {
        let dir = std::env::temp_dir().join(format!("space-test-json-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a b.bin"), vec![0u8; 5]).unwrap();
        let (tx, _rx) = mpsc::channel();
        let tree = build_tree(
            &dir,
            &[
                "node_modules".to_string(),
                ".git".to_string(),
                "target".to_string(),
            ],
            Arc::new(AtomicBool::new(false)),
            tx,
        )
        .unwrap();
        let json = export_json(&tree);
        assert!(json.contains("\"name\":\"a b.bin\""), "{json}");
        assert!(json.contains("\"children\":["));
        let parsed = parse_export(&json).expect("roundtrip");
        assert_eq!(parsed.root.size, 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicates_groups_identical_files() {
        let dir = std::env::temp_dir().join(format!("space-test-dup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.bin"), vec![1u8; 32]).unwrap();
        std::fs::write(dir.join("b.bin"), vec![1u8; 32]).unwrap();
        std::fs::write(dir.join("c.bin"), vec![2u8; 32]).unwrap();
        let (tx, _rx) = mpsc::channel();
        let tree = build_tree(&dir, &[], Arc::new(AtomicBool::new(false)), tx).unwrap();
        let groups = find_duplicates(&tree);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].paths.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn breakdown_and_top_files() {
        let dir = std::env::temp_dir().join(format!("space-test-brk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("img.png"), vec![0u8; 10]).unwrap();
        std::fs::write(dir.join("big.mp4"), vec![0u8; 500]).unwrap();
        let (tx, _rx) = mpsc::channel();
        let tree = build_tree(&dir, &[], Arc::new(AtomicBool::new(false)), tx).unwrap();
        let brk = breakdown(&tree);
        assert_eq!(brk.len(), 2);
        assert_eq!(brk[0].0, "Vidéos");
        let top = top_files(&tree, 1);
        assert_eq!(top.len(), 1);
        assert_eq!(tree.nodes[top[0]].name, "big.mp4");
        assert!(empty_dirs(&tree).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_latest_tag_keeps_v_prefix() {
        assert_eq!(
            parse_latest_tag(r#"{"tag_name":"v0.4.0","other":1}"#),
            Some("v0.4.0".to_string())
        );
        assert_eq!(parse_latest_tag("not json"), None);
    }

    #[test]
    fn version_parsing() {
        assert_eq!(parse_version("v0.2.0"), Some((0, 2, 0)));
        assert_eq!(parse_version("0.10.3"), Some((0, 10, 3)));
        assert!(parse_version("v1.0").is_none());
    }

    #[test]
    fn build_tree_aggregates_sizes() {
        let dir = std::env::temp_dir().join(format!("space-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.bin"), vec![0u8; 100]).unwrap();
        std::fs::write(dir.join("sub").join("b.bin"), vec![0u8; 250]).unwrap();
        let (tx, _rx) = mpsc::channel();
        let tree = build_tree(
            &dir,
            &[
                "node_modules".to_string(),
                ".git".to_string(),
                "target".to_string(),
            ],
            Arc::new(AtomicBool::new(false)),
            tx,
        )
        .unwrap();
        assert_eq!(tree.nodes[0].size, 350);
        assert_eq!(tree.nodes.len(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
