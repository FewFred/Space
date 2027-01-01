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
    parent: Option<usize>,
    children: Vec<usize>,
}

struct Tree {
    nodes: Vec<Node>,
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

// Dossiers jamais scannés : bruit massif, rarement utile.
const EXCLUDED_DIRS: [&str; 3] = ["node_modules", ".git", "target"];

fn is_excluded(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| EXCLUDED_DIRS.contains(&n.to_str().unwrap_or("")))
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
}

fn get_or_create(
    nodes: &mut Vec<Node>,
    by_path: &mut HashMap<PathBuf, usize>,
    path: &Path,
    is_dir: bool,
    size: u64,
) -> usize {
    if let Some(&id) = by_path.get(path) {
        return id;
    }
    let parent_id = path.parent().and_then(|p| {
        if p.as_os_str().is_empty() {
            None
        } else {
            Some(get_or_create(nodes, by_path, p, true, 0))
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
    cancel: Arc<AtomicBool>,
    tx: mpsc::Sender<ScanMsg>,
) -> Result<Tree, String> {
    let walker = jwalk::WalkDir::new(root)
        .follow_links(false)
        .sort(false)
        .process_read_dir(|_depth, _path, _state, entries| {
            for e in entries.iter_mut().flatten() {
                if e.file_type().is_symlink()
                    || (e.file_type().is_dir()
                        && (is_excluded(&e.path()) || is_reparse_point(&e.path())))
                {
                    e.read_children = None;
                }
            }
        });

    let mut raw: Vec<Raw> = Vec::new();
    let mut files: u64 = 0;
    let mut bytes: u64 = 0;
    let mut since_progress = 0u32;

    for entry in walker {
        if cancel.load(Ordering::Relaxed) {
            return Err("__cancelled__".into());
        }
        let Ok(entry) = entry else { continue };
        if entry.depth() == 0 || entry.file_type().is_symlink() || is_excluded(&entry.path()) {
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
            });
        } else if entry.file_type().is_file() {
            let Ok(meta) = entry.metadata() else { continue };
            raw.push(Raw {
                path,
                is_dir: false,
                size: meta.len(),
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
        parent: None,
        children: Vec::new(),
    });
    by_path.insert(root.to_path_buf(), 0);
    for r in raw {
        get_or_create(&mut nodes, &mut by_path, &r.path, r.is_dir, r.size);
    }
    for i in (0..nodes.len()).rev() {
        if nodes[i].is_dir {
            nodes[i].size = nodes[i].children.iter().map(|&c| nodes[c].size).sum();
        }
    }
    let _ = tx.send(ScanMsg::Progress { files, bytes });
    Ok(Tree { nodes })
}

fn start_scan(root: PathBuf) -> (Receiver<ScanMsg>, Arc<AtomicBool>) {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_worker = cancel.clone();
    std::thread::spawn(move || match build_tree(&root, cancel_worker, tx.clone()) {
        Ok(tree) => {
            let _ = tx.send(ScanMsg::Done(Ok(tree)));
        }
        Err(e) if e == "__cancelled__" => {
            let _ = tx.send(ScanMsg::Cancelled);
        }
        Err(e) => {
            let _ = tx.send(ScanMsg::Done(Err(e)));
        }
    });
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

// ---------- Export JSON ----------

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn write_json_node(tree: &Tree, id: usize, out: &mut String) {
    let n = &tree.nodes[id];
    out.push_str(&format!(
        "{{\"name\":\"{}\",\"path\":\"{}\",\"size\":{},\"is_dir\":{},\"children\":[",
        json_escape(&n.name),
        json_escape(&n.path.display().to_string()),
        n.size,
        n.is_dir
    ));
    for (i, &child) in n.children.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_json_node(tree, child, out);
    }
    out.push(']');
    out.push('}');
}

fn export_json(tree: &Tree) -> String {
    let mut out = String::from("{\"root\":");
    write_json_node(tree, 0, &mut out);
    out.push('}');
    out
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
    let Ok(content) = std::fs::read_to_string(history_path()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    let mut chars = content.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' if !in_str => {
                in_str = true;
                cur.clear();
            }
            '"' if in_str => {
                in_str = false;
                out.push(PathBuf::from(std::mem::take(&mut cur)));
            }
            '\\' if in_str => match chars.next() {
                Some('n') => cur.push('\n'),
                Some('r') => cur.push('\r'),
                Some('t') => cur.push('\t'),
                Some(other) => cur.push(other),
                None => {}
            },
            _ if in_str => cur.push(ch),
            _ => {}
        }
    }
    out
}

fn save_history(history: &[PathBuf]) {
    let path = history_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = history
        .iter()
        .map(|p| format!("\"{}\"", json_escape(&p.display().to_string())))
        .collect::<Vec<_>>()
        .join(",");
    let _ = std::fs::write(path, format!("[{body}]"));
}

// ---------- Vue ----------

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
    sort_mode: SortMode,
    dark: bool,
    history: Vec<PathBuf>,
    pending_delete: Option<PathBuf>,
    rx: Option<Receiver<ScanMsg>>,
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
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filtrer par nom..."));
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
                .unwrap_or(false);
            if changed {
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        });
        Self {
            target,
            filter,
            sort_mode: SortMode::SizeDesc,
            dark: false,
            history: load_history(),
            pending_delete: None,
            rx: None,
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
        self.pending_delete = None;
        self.view_root = id;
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
                    self.tree = Some(tree);
                    self.view_root = 0;
                    self.pending_delete = None;
                    self.scanning = false;
                    self.rx = None;
                    self.cancel = None;
                    self.status = "Scan terminé.".into();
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
        self.pending_delete = None;
        let (rx, cancel) = start_scan(path);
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
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(p) = rfd::FileDialog::new().pick_folder() {
                            let value = p.display().to_string();
                            this.target.update(cx, |state, input_cx| {
                                state.set_value(value, window, input_cx);
                            });
                            cx.notify();
                        }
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
                        .on_click(cx.listener(|this, _, _window, cx| {
                            let Some(tree) = &this.tree else { return };
                            let json = export_json(tree);
                            if let Some(dest) = rfd::FileDialog::new()
                                .set_file_name("scan.json")
                                .save_file()
                            {
                                match std::fs::write(&dest, json) {
                                    Ok(()) => {
                                        this.status =
                                            format!("Exporté : {}", dest.display()).into();
                                    }
                                    Err(e) => {
                                        this.status = format!("Export impossible : {e}").into();
                                    }
                                }
                                cx.notify();
                            }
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
        let query = self.filter.read(cx).value().to_lowercase();
        let mut rows: Vec<usize> = tree.nodes[self.view_root]
            .children
            .iter()
            .copied()
            .filter(|&id| query.is_empty() || tree.nodes[id].name.to_lowercase().contains(&query))
            .collect();
        match self.sort_mode {
            SortMode::SizeDesc => {
                rows.sort_unstable_by_key(|&id| std::cmp::Reverse(tree.nodes[id].size))
            }
            SortMode::SizeAsc => rows.sort_unstable_by_key(|&id| tree.nodes[id].size),
            SortMode::NameAsc => rows.sort_unstable_by_key(|&id| tree.nodes[id].name.clone()),
        }
        let total = tree.nodes[self.view_root].size.max(1);
        let list = v_flex()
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
            .child(
                Button::new("sort")
                    .ghost()
                    .label(self.sort_mode.label())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sort_mode = this.sort_mode.next();
                        cx.notify();
                    })),
            )
            .child(Input::new(&self.filter));
        let mut body = v_flex().gap_1().min_h_0();
        for id in rows {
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
                    .selected(self.view_root == id)
                    .label(label)
                    .when(is_dir, |b| {
                        b.on_click(cx.listener(move |this, _, _, cx| {
                            this.set_view_root(id);
                            cx.notify();
                        }))
                    }),
            );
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
                        cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                            if this.pending_delete.as_ref() == Some(&path) {
                                match trash::delete(&path) {
                                    Ok(()) => {
                                        this.status =
                                            format!("Envoyé à la corbeille : {}", path.display())
                                                .into();
                                    }
                                    Err(e) => {
                                        this.status =
                                            format!("Suppression impossible : {e}").into();
                                    }
                                }
                                this.pending_delete = None;
                                cx.notify();
                            } else {
                                this.pending_delete = Some(path.clone());
                                let name = path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default();
                                this.status = format!(
                                    "Supprimer {name} ? Clic droit à nouveau pour confirmer."
                                )
                                .into();
                                cx.notify();
                            }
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                if event.keystroke.key == "escape" {
                    if let Some(tree) = &this.tree {
                        if let Some(parent) = tree.nodes[this.view_root].parent {
                            this.set_view_root(parent);
                            cx.notify();
                        }
                    }
                }
            }))
            .child(self.render_toolbar(cx))
            .when_some(self.render_history(cx), |el, row| el.child(row))
            .child(
                h_flex()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_list(cx))
                    .child(self.render_content(cx)),
            )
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
            theme.colors.background = c(0xf7f6f3);
            theme.colors.foreground = c(0x2f3437);
            theme.colors.muted = c(0xf9f9f8);
            theme.colors.group_box = c(0xffffff);
            theme.colors.muted_foreground = c(0x787774);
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
            apply_theme(cx, false);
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
        let tree = build_tree(&dir, Arc::new(AtomicBool::new(false)), tx).unwrap();
        assert_eq!(tree.nodes[0].size, 10);
        assert!(tree.nodes.iter().all(|n| !is_excluded(&n.path)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_tree_cancelled_returns_error() {
        let dir = std::env::temp_dir().join(format!("space-test-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cancel = Arc::new(AtomicBool::new(true));
        let (tx, _rx) = mpsc::channel();
        assert!(build_tree(&dir, cancel, tx).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_export_escapes_and_nests() {
        let dir = std::env::temp_dir().join(format!("space-test-json-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a b.bin"), vec![0u8; 5]).unwrap();
        let (tx, _rx) = mpsc::channel();
        let tree = build_tree(&dir, Arc::new(AtomicBool::new(false)), tx).unwrap();
        let json = export_json(&tree);
        assert!(json.contains("\"name\":\"a b.bin\""), "{json}");
        assert!(json.contains("\"children\":["));
        assert_eq!(json_escape("a\"b\\c"), "a\\\"b\\\\c");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_tree_aggregates_sizes() {
        let dir = std::env::temp_dir().join(format!("space-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.bin"), vec![0u8; 100]).unwrap();
        std::fs::write(dir.join("sub").join("b.bin"), vec![0u8; 250]).unwrap();
        let (tx, _rx) = mpsc::channel();
        let tree = build_tree(&dir, Arc::new(AtomicBool::new(false)), tx).unwrap();
        assert_eq!(tree.nodes[0].size, 350);
        assert_eq!(tree.nodes.len(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
