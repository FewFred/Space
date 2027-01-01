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
use gpui_kit::Focusable as _;
use gpui_kit::FontWeight;
use gpui_kit::InteractiveElement as _;
use gpui_kit::{
    div, px, relative, AppContext as _, Context, Entity, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, ParentElement as _, Render, SharedString, Styled as _, Task, Window,
};

use crate::analysis::*;
use crate::model::*;
use crate::persistence::*;
use crate::scanner::*;
use crate::treemap::*;

// ---------- Vue ----------

pub enum DialogKind {
    Folder,
    Save,
    Open,
}

pub enum DialogMsg {
    Folder(Option<PathBuf>),
    Save(Option<PathBuf>),
    Open(Option<PathBuf>),
}

pub enum BgMsg {
    Duplicates(Vec<DupGroup>),
    DupTrash(Result<usize, String>),
    Update(Option<String>),
}

pub fn remove_from_tree(tree: &mut Tree, id: usize) {
    if id == 0 || id >= tree.nodes.len() || tree.nodes[id].removed {
        return;
    }
    let size = tree.nodes[id].size;
    tree.nodes[id].removed = true;
    if let Some(parent) = tree.nodes[id].parent {
        tree.nodes[parent].children.retain(|&c| c != id);
        let mut cur = Some(parent);
        while let Some(p) = cur {
            tree.nodes[p].size = tree.nodes[p].size.saturating_sub(size);
            cur = tree.nodes[p].parent;
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum ListMode {
    Children,
    TopFiles,
    EmptyDirs,
    OldFiles,
    Duplicates,
    Compare,
}

#[derive(Clone)]
pub struct ContextMenu {
    pub path: PathBuf,
    pub is_dir: bool,
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, PartialEq)]
pub enum SortMode {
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

pub struct App {
    pub target: Entity<InputState>,
    pub filter: Entity<InputState>,
    pub exclusions: Entity<InputState>,
    pub sort_mode: SortMode,
    pub dark: bool,
    pub mode: ListMode,
    pub duplicates: Vec<DupGroup>,
    pub compare: Vec<(String, i64)>,
    pub context_menu: Option<ContextMenu>,
    pub pending_dup_delete: bool,
    pub selected: Option<usize>,
    pub history: Vec<PathBuf>,
    pub rx: Option<Receiver<ScanMsg>>,
    pub dialog_rx: Option<Receiver<DialogMsg>>,
    pub bg_rx: Option<Receiver<BgMsg>>,
    pub dups_pending: bool,
    pub dup_victims: Vec<PathBuf>,
    pub scan_id: u64,
    pub rows_cache: Option<(u64, ListMode, usize, String, SortMode, Vec<usize>)>,
    pub breakdown_cache: Option<Vec<(&'static str, u64, usize)>>,
    pub pending_target: Option<String>,
    pub cancel: Option<Arc<AtomicBool>>,
    pub scanning: bool,
    pub progress_files: u64,
    pub progress_bytes: u64,
    pub elapsed: Option<Instant>,
    pub tree: Option<Tree>,
    pub view_root: usize,
    pub status: SharedString,
    pub _poll: Task<()>,
    pub _subscriptions: Vec<gpui_kit::Subscription>,
}

impl App {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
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
            let busy = this
                .update(cx, |this, _cx| {
                    this.scanning || this.dialog_rx.is_some() || this.bg_rx.is_some()
                })
                .unwrap_or(false);
            cx.background_executor()
                .timer(Duration::from_millis(if busy { 100 } else { 1000 }))
                .await;
            let changed = this
                .update(cx, |this, _cx| this.poll_scan())
                .unwrap_or(false)
                || this
                    .update(cx, |this, cx| this.poll_dialog(cx))
                    .unwrap_or(false)
                || this.update(cx, |this, _cx| this.poll_bg()).unwrap_or(false);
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
            bg_rx: None,
            dups_pending: false,
            dup_victims: Vec::new(),
            scan_id: 0,
            rows_cache: None,
            breakdown_cache: None,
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
        if let Some(tree) = &self.tree {
            if id >= tree.nodes.len() || tree.nodes[id].removed {
                self.view_root = 0;
                self.context_menu = None;
                return;
            }
        }
        self.view_root = id;
        self.context_menu = None;
    }

    fn compute_duplicates_bg(&mut self) {
        let Some(tree) = &self.tree else { return };
        let entries: Vec<(PathBuf, u64)> = tree
            .nodes
            .iter()
            .filter(|n| !n.is_dir && !n.removed)
            .map(|n| (n.path.clone(), n.size))
            .collect();
        let (tx, rx) = mpsc::channel();
        self.bg_rx = Some(rx);
        self.dups_pending = true;
        std::thread::spawn(move || {
            let _ = tx.send(BgMsg::Duplicates(find_duplicates_from(entries)));
        });
    }

    fn trash_duplicates_bg(&mut self) {
        let victims: Vec<PathBuf> = self
            .duplicates
            .iter()
            .flat_map(|g| g.paths.iter().skip(1).cloned())
            .collect();
        self.dup_victims = victims.clone();
        let (tx, rx) = mpsc::channel();
        self.bg_rx = Some(rx);
        std::thread::spawn(move || {
            let refs: Vec<&Path> = victims.iter().map(|p| p.as_path()).collect();
            let result = trash::delete_all(refs)
                .map(|()| victims.len())
                .map_err(|e| e.to_string());
            let _ = tx.send(BgMsg::DupTrash(result));
        });
    }

    fn check_update_bg(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.bg_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(BgMsg::Update(check_latest_version()));
        });
    }

    fn poll_bg(&mut self) -> bool {
        let Some(rx) = self.bg_rx.take() else {
            return false;
        };
        let Ok(msg) = rx.try_recv() else {
            self.bg_rx = Some(rx);
            return false;
        };
        match msg {
            BgMsg::Duplicates(groups) => {
                self.duplicates = groups;
                self.dups_pending = false;
                self.status = "Doublons calculés.".into();
            }
            BgMsg::DupTrash(Ok(deleted)) => {
                if let Some(tree) = &mut self.tree {
                    for v in &self.dup_victims {
                        if let Some(id) = tree.nodes.iter().position(|n| &n.path == v) {
                            remove_from_tree(tree, id);
                        }
                    }
                }
                self.dup_victims.clear();
                self.duplicates.clear();
                self.pending_dup_delete = false;
                self.status = format!("{deleted} doublons envoyés à la corbeille.").into();
            }
            BgMsg::DupTrash(Err(e)) => {
                self.pending_dup_delete = false;
                self.status = format!("Corbeille partielle : {e}").into();
            }
            BgMsg::Update(tag) => match tag {
                Some(tag) => {
                    let latest = parse_version(&tag);
                    let current = parse_version(env!("CARGO_PKG_VERSION"));
                    self.status = if latest > current {
                        format!("Version {tag} disponible : https://github.com/FewFred/Space/releases/tag/{tag}").into()
                    } else {
                        format!("Version à jour ({tag}).").into()
                    };
                }
                None => {
                    self.status = "Vérification impossible (réseau ?).".into();
                }
            },
        }
        true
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
                    self.scan_id += 1;
                    self.rows_cache = None;
                    self.breakdown_cache = None;
                    self.pending_dup_delete = false;
                    self.dups_pending = false;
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
                    })),
            )
            .child(
                Button::new("update")
                    .label("Màj")
                    .on_click(cx.listener(|this, _, _, _cx| {
                        this.check_update_bg();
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

    fn visible_rows(&mut self, cx: &Context<Self>) -> Vec<usize> {
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        let key = (
            self.scan_id,
            self.mode,
            self.view_root,
            self.filter.read(cx).value().to_lowercase(),
            self.sort_mode,
        );
        if let Some((sid, mode, root, query, sort, rows)) = &self.rows_cache {
            if *sid == key.0
                && *mode == key.1
                && *root == key.2
                && *query == key.3
                && *sort == key.4
            {
                return rows.clone();
            }
        }
        let rows = match self.mode {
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
        };
        self.rows_cache = Some((key.0, key.1, key.2, key.3, key.4, rows.clone()));
        rows
    }

    fn render_breakdown(&mut self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let Some(tree) = &self.tree else {
            return None;
        };
        if self.breakdown_cache.is_none() {
            self.breakdown_cache = Some(breakdown(tree));
        }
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
        for (label, bytes, count) in self.breakdown_cache.as_ref().unwrap().iter().copied() {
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

    fn render_context_menu(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let menu = self.context_menu.clone()?;
        let path = menu.path.clone();
        let open_path = path.clone();
        let trash_path = path.clone();
        let is_dir = menu.is_dir;
        let vp = window.viewport_size();
        let x = menu.x.min(f32::from(vp.width) - 240.0).max(0.0);
        let y = menu.y.min(f32::from(vp.height) - 120.0).max(0.0);
        let menu_el = v_flex()
            .absolute()
            .left(px(x))
            .top(px(y))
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
                                if let Some(tree) = &mut this.tree {
                                    if let Some(id) =
                                        tree.nodes.iter().position(|n| n.path == trash_path)
                                    {
                                        remove_from_tree(tree, id);
                                    }
                                }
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
        let cached_rows = self.visible_rows(cx);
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
        let total = if self.mode == ListMode::Children {
            tree.nodes[self.view_root].size.max(1)
        } else {
            tree.nodes[0].size.max(1)
        };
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
                            this.pending_dup_delete = false;
                            this.mode = mode;
                            this.selected = None;
                            if mode == ListMode::Duplicates && !this.dups_pending {
                                this.compute_duplicates_bg();
                            }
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
                            .on_click(cx.listener(|this, _, _, _cx| {
                                if this.pending_dup_delete {
                                    this.trash_duplicates_bg();
                                } else {
                                    this.pending_dup_delete = true;
                                }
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
                let rows = cached_rows.clone();
                let shown: Vec<usize> = rows.iter().take(5000).copied().collect();
                if rows.len() > shown.len() {
                    body = body.child(div().text_color(cx.theme().muted_foreground).child(
                        format!("Affichage limité à 5000 lignes sur {}.", rows.len()),
                    ));
                }
                for id in shown {
                    let n = &tree.nodes[id];
                    let pct = 100.0 * n.size as f32 / total as f32;
                    let label = format!(
                        "{} {}  {}  ({:.1} %)  {}",
                        if n.is_dir { "Dossier" } else { "Fichier" },
                        n.name,
                        format_size(n.size),
                        pct,
                        n.path.display()
                    );
                    let is_dir = n.is_dir && !n.children.is_empty();
                    let row_path = n.path.clone();
                    let row_is_dir = n.is_dir;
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
                            })
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                                    this.context_menu = Some(ContextMenu {
                                        path: row_path.clone(),
                                        is_dir: row_is_dir,
                                        x: f32::from(event.position.x),
                                        y: f32::from(event.position.y),
                                    });
                                    cx.notify();
                                }),
                            ),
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
            .filter(|&&c| !tree.nodes[c].removed)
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
                    .overflow_hidden()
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
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.target.read(cx).focus_handle(cx).is_focused(window)
                    || this.filter.read(cx).focus_handle(cx).is_focused(window)
                    || this.exclusions.read(cx).focus_handle(cx).is_focused(window)
                {
                    return;
                }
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
            .when_some(self.render_context_menu(window, cx), |el, menu| {
                el.child(menu)
            })
    }
}

pub fn c(hex: u32) -> gpui_kit::Hsla {
    gpui_kit::rgb(hex).into()
}

pub fn apply_theme(cx: &mut gpui_kit::App, dark: bool) {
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
