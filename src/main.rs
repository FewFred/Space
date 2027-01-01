#![cfg_attr(windows, windows_subsystem = "windows")]

mod analysis;
mod model;
mod persistence;
mod scanner;
mod treemap;
mod ui;

use gpui_kit::TitlebarOptions;
use gpui_kit::{px, size, AppContext as _, Bounds, TaskExt as _, WindowBounds, WindowOptions};
use persistence::load_settings;
use ui::apply_theme;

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
                |window, cx| cx.new(|cx| ui::App::new(window, cx)),
            )
            .detach_and_log_err(cx);
        });
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;
    use std::sync::Arc;

    use crate::analysis::*;
    use crate::model::*;
    use crate::persistence::*;

    use crate::scanner::*;
    use crate::treemap::*;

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
        assert_eq!(parse_version("v1.0.0-beta.1"), Some((1, 0, 0)));
        assert!(parse_version("v1.0").is_none());
    }

    #[test]
    fn exclusions_are_case_insensitive() {
        let excluded = vec!["node_modules".to_string(), "target".to_string()];
        assert!(is_excluded(
            std::path::Path::new("C:/x/Node_Modules"),
            &excluded
        ));
        assert!(is_excluded(std::path::Path::new("C:/x/TARGET"), &excluded));
        assert!(!is_excluded(std::path::Path::new("C:/x/src"), &excluded));
    }

    #[test]
    fn empty_dirs_skips_root_and_hidden_parents() {
        let dir = std::env::temp_dir().join(format!("space-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("empty")).unwrap();
        std::fs::create_dir_all(dir.join("with_excluded")).unwrap();
        std::fs::create_dir_all(dir.join("with_excluded").join("node_modules")).unwrap();
        std::fs::create_dir_all(dir.join("with_file")).unwrap();
        std::fs::write(dir.join("with_file").join("f.txt"), b"x").unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let tree = build_tree(
            &dir,
            &["node_modules".to_string()],
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            tx,
        )
        .unwrap();
        let ids = empty_dirs(&tree);
        let names: Vec<&str> = ids.iter().map(|&i| tree.nodes[i].name.as_str()).collect();
        assert_eq!(names, vec!["empty"]);
    }

    #[test]
    fn old_files_uses_modified() {
        let dir = std::env::temp_dir().join(format!("space-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("new.txt"), b"x").unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let tree = build_tree(
            &dir,
            &[],
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            tx,
        )
        .unwrap();
        let old = old_files(&tree, std::time::SystemTime::now(), 180);
        assert!(old.is_empty());
    }

    #[test]
    fn settings_round_trip() {
        let path = std::env::temp_dir().join(format!("space-settings-{}.json", std::process::id()));
        let s = Settings {
            dark: true,
            sort: "name".into(),
            exclusions: Some(vec!["node_modules".into(), "target".into()]),
        };
        save_settings_to(&path, &s);
        let loaded = load_settings_from(&path);
        assert_eq!(loaded.dark, s.dark);
        assert_eq!(loaded.sort, s.sort);
        assert_eq!(loaded.exclusions, s.exclusions);
        let empty = Settings {
            dark: false,
            sort: "desc".into(),
            exclusions: Some(vec![]),
        };
        save_settings_to(&path, &empty);
        assert_eq!(load_settings_from(&path).exclusions, Some(vec![]));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn duplicate_content_requires_byte_equality() {
        let dir = std::env::temp_dir().join(format!("space-dup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.bin"), b"hello").unwrap();
        std::fs::write(dir.join("b.bin"), b"hello").unwrap();
        std::fs::write(dir.join("c.bin"), b"hellx").unwrap();
        let entries = vec![
            (dir.join("a.bin"), 5),
            (dir.join("b.bin"), 5),
            (dir.join("c.bin"), 5),
        ];
        let groups = find_duplicates_from(entries);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].paths.len(), 2);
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
