use crate::model::{is_excluded, is_reparse_point, Node, Tree};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

// ---------- Scan ----------

pub enum ScanMsg {
    Progress { files: u64, bytes: u64 },
    Done(Result<Tree, String>),
    Cancelled,
}

pub struct Raw {
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
    pub hidden: bool,
}

pub fn get_or_create(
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
        removed: false,
        has_hidden: false,
    });
    if let Some(pid) = parent_id {
        nodes[pid].children.push(id);
    }
    by_path.insert(path.to_path_buf(), id);
    id
}

pub fn build_tree(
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
        if entry.depth() == 0 {
            continue;
        }
        let path = entry.path();
        let is_dir = entry.file_type().is_dir();
        if entry.file_type().is_symlink()
            || is_excluded(&path, excluded)
            || (is_dir && is_reparse_point(&path))
        {
            // Marqueur : le parent n'est pas vide sur le disque, juste masqué.
            raw.push(Raw {
                path,
                is_dir,
                size: 0,
                modified: None,
                hidden: true,
            });
            continue;
        }
        if is_dir {
            raw.push(Raw {
                path,
                is_dir: true,
                size: 0,
                modified: None,
                hidden: false,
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
                hidden: false,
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

    // Pas de tri : get_or_create cree les parents recursivement.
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
        removed: false,
        has_hidden: false,
    });
    by_path.insert(root.to_path_buf(), 0);
    for r in raw {
        if r.hidden {
            if let Some(parent) = r.path.parent() {
                let pid = get_or_create(&mut nodes, &mut by_path, parent, true, 0, None);
                nodes[pid].has_hidden = true;
            }
            continue;
        }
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

pub fn start_scan(root: PathBuf, excluded: Vec<String>) -> (Receiver<ScanMsg>, Arc<AtomicBool>) {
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
