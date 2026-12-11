//! Folder scanning for the Files sidebar tab and the Ctrl+O picker: directories plus
//! .md / .markdown / .txt files, hidden entries skipped, sorted folders first. Runs on a
//! worker thread. Owned by the `ui` builder.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    pub dir: bool,
    pub depth: u16,
}

const MAX_DEPTH: u16 = 6;
const MAX_ENTRIES: usize = 5000;

/// Folders never shown or descended into.
fn skip_dir(name: &str) -> bool {
    matches!(name, "target" | "node_modules")
}

fn is_doc(name: &str) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else { return false };
    ["md", "markdown", "txt"].iter().any(|e| ext.eq_ignore_ascii_case(e))
}

/// Recursive listing of markdown files under `root` (max depth 6, max 5000 entries),
/// for the Ctrl+O picker. Blocking: call on a thread.
/// Returns files only (depth = folder levels below root), in tree order.
pub fn scan_tree(root: &Path) -> Vec<Entry> {
    let mut out = Vec::new();
    walk(root, 0, &mut out);
    out
}

fn walk(dir: &Path, depth: u16, out: &mut Vec<Entry>) {
    for e in scan_dir(dir) {
        if out.len() >= MAX_ENTRIES {
            return;
        }
        if e.dir {
            if depth + 1 < MAX_DEPTH {
                walk(&e.path, depth + 1, out);
            }
        } else {
            out.push(Entry { depth, ..e });
        }
    }
}

/// One directory level (for the lazily expanded sidebar tree). Blocking.
/// Folders first, then files, each sorted by name (case-insensitive). depth = 0.
pub fn scan_dir(dir: &Path) -> Vec<Entry> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(bool, String, PathBuf)> = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') {
            continue;
        }
        // file_type does not follow symlinks; metadata does (links to folders count).
        let dir = match e.file_type() {
            Ok(t) if t.is_symlink() => e.path().is_dir(),
            Ok(t) => t.is_dir(),
            Err(_) => continue,
        };
        if dir && skip_dir(name) || !dir && !is_doc(name) {
            continue;
        }
        out.push((dir, name.to_lowercase(), e.path()));
        if out.len() >= MAX_ENTRIES {
            break;
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    out.into_iter().map(|(dir, _, path)| Entry { path, dir, depth: 0 }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan() {
        let root = std::env::temp_dir().join(format!("mded-files-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["b", "A", "A/deep", ".git", "target", "node_modules"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in ["z.md", "Y.markdown", "x.TXT", "w.rs", ".hidden.md", "A/a.md", "A/deep/d.md", "target/t.md", ".git/g.md"] {
            std::fs::write(root.join(f), "x").unwrap();
        }
        let names: Vec<String> =
            scan_dir(&root).iter().map(|e| e.path.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["A", "b", "x.TXT", "Y.markdown", "z.md"]);
        let tree = scan_tree(&root);
        let rel: Vec<(String, u16)> = tree
            .iter()
            .map(|e| (e.path.strip_prefix(&root).unwrap().to_string_lossy().into_owned(), e.depth))
            .collect();
        assert_eq!(
            rel,
            [
                ("A/deep/d.md".to_string(), 2),
                ("A/a.md".to_string(), 1),
                ("x.TXT".to_string(), 0),
                ("Y.markdown".to_string(), 0),
                ("z.md".to_string(), 0)
            ]
        );
        assert!(tree.iter().all(|e| !e.dir));
        let _ = std::fs::remove_dir_all(&root);
    }
}
