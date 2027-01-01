use crate::model::{category_of, Tree};
use std::io::Read;
use std::path::{Path, PathBuf};

// ---------- Export / import JSON ----------

#[derive(serde::Serialize, serde::Deserialize)]
pub struct NodeExport {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
    pub modified_unix: Option<i64>,
    pub children: Vec<NodeExport>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ScanExport {
    pub root: NodeExport,
}

pub fn to_export(tree: &Tree, id: usize) -> NodeExport {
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

pub fn export_json(tree: &Tree) -> String {
    serde_json::to_string(&ScanExport {
        root: to_export(tree, 0),
    })
    .unwrap_or_default()
}

pub fn parse_export(text: &str) -> Option<ScanExport> {
    serde_json::from_str(text).ok()
}

pub fn collect_export_sizes(node: &NodeExport, map: &mut std::collections::HashMap<String, u64>) {
    // Fichiers seulement : les dossiers sont des agregats, leurs deltas pollueraient la comparaison.
    if !node.is_dir {
        map.insert(node.path.clone(), node.size);
    }
    for child in &node.children {
        collect_export_sizes(child, map);
    }
}

pub fn collect_tree_sizes(tree: &Tree, map: &mut std::collections::HashMap<String, u64>) {
    for n in &tree.nodes {
        if !n.is_dir && !n.removed {
            map.insert(n.path.display().to_string(), n.size);
        }
    }
}

// ---------- Analyses pures ----------

pub fn top_files(tree: &Tree, limit: usize) -> Vec<usize> {
    let mut ids: Vec<usize> = tree
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| !n.is_dir && !n.removed && n.size > 0)
        .map(|(i, _)| i)
        .collect();
    ids.sort_unstable_by_key(|&i| std::cmp::Reverse(tree.nodes[i].size));
    ids.truncate(limit);
    ids
}

pub fn empty_dirs(tree: &Tree) -> Vec<usize> {
    tree.nodes
        .iter()
        .enumerate()
        .filter(|(i, n)| {
            *i != 0 && !n.removed && n.is_dir && n.children.is_empty() && !n.has_hidden
        })
        .map(|(i, _)| i)
        .collect()
}

pub fn old_files(tree: &Tree, now: std::time::SystemTime, max_age_days: u64) -> Vec<usize> {
    let cutoff = now - std::time::Duration::from_secs(max_age_days * 86_400);
    tree.nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| !n.is_dir && !n.removed && n.modified.is_some_and(|m| m < cutoff))
        .map(|(i, _)| i)
        .collect()
}

pub fn breakdown(tree: &Tree) -> Vec<(&'static str, u64, usize)> {
    let mut acc: std::collections::HashMap<&'static str, (u64, usize)> =
        std::collections::HashMap::new();
    for n in &tree.nodes {
        if n.is_dir || n.removed {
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

pub fn fnv1a(path: &Path) -> Option<u64> {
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
pub struct DupGroup {
    pub size: u64,
    pub paths: Vec<PathBuf>,
}

#[cfg(windows)]
pub fn is_cloud_only(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const RECALL_ON_DATA_ACCESS: u32 = 0x400;
    const OFFLINE: u32 = 0x1000;
    std::fs::metadata(path)
        .map(|m| m.file_attributes() & (RECALL_ON_DATA_ACCESS | OFFLINE) != 0)
        .unwrap_or(false)
}
#[cfg(not(windows))]
pub fn is_cloud_only(_path: &Path) -> bool {
    false
}

// shortcut: les hardlinks NTFS (meme inode, deux noms) ne sont pas detectables
// avec l'API std ; ils restent groupes comme des doublons, suppression reversible.
pub fn same_content(a: &Path, b: &Path) -> bool {
    let (Ok(mut fa), Ok(mut fb)) = (std::fs::File::open(a), std::fs::File::open(b)) else {
        return false;
    };
    let mut ba = [0u8; 8192];
    let mut bb = [0u8; 8192];
    loop {
        let (Ok(na), Ok(nb)) = (fa.read(&mut ba), fb.read(&mut bb)) else {
            return false;
        };
        if na != nb || ba[..na] != bb[..nb] {
            return false;
        }
        if na == 0 {
            return true;
        }
    }
}

pub fn find_duplicates_from(entries: Vec<(PathBuf, u64)>) -> Vec<DupGroup> {
    let mut by_size: std::collections::HashMap<u64, Vec<PathBuf>> =
        std::collections::HashMap::new();
    for (path, size) in entries {
        if size > 0 {
            by_size.entry(size).or_default().push(path);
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
            if !is_cloud_only(&p) {
                if let Some(h) = fnv1a(&p) {
                    by_hash.entry(h).or_default().push(p);
                }
            }
        }
        for mut group in by_hash.into_values() {
            if group.len() <= 1 {
                continue;
            }
            group.sort();
            // FNV-1a seul ne suffit pas : on verifie octet par octet avant de regrouper.
            let mut verified: Vec<Vec<PathBuf>> = Vec::new();
            for p in group {
                let mut placed = false;
                for g in &mut verified {
                    if same_content(&g[0], &p) {
                        g.push(p.clone());
                        placed = true;
                        break;
                    }
                }
                if !placed {
                    verified.push(vec![p]);
                }
            }
            for g in verified {
                if g.len() > 1 {
                    out.push(DupGroup { size, paths: g });
                }
            }
        }
    }
    out.sort_unstable_by_key(|g| std::cmp::Reverse(g.size));
    out
}

pub fn find_duplicates(tree: &Tree) -> Vec<DupGroup> {
    let entries: Vec<(PathBuf, u64)> = tree
        .nodes
        .iter()
        .filter(|n| !n.is_dir && !n.removed)
        .map(|n| (n.path.clone(), n.size))
        .collect();
    find_duplicates_from(entries)
}

pub fn parse_version(tag: &str) -> Option<(u64, u64, u64)> {
    let t = tag.strip_prefix('v').unwrap_or(tag);
    let t = t.split('-').next().unwrap_or(t); // ignore les suffixes pre-release
    let mut parts = t.split('.');
    Some((
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ))
}

pub fn parse_latest_tag(text: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Latest {
        tag_name: String,
    }
    serde_json::from_str::<Latest>(text)
        .ok()
        .map(|l| l.tag_name)
}

pub fn check_latest_version() -> Option<String> {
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
