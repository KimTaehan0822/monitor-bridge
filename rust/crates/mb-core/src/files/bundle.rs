//! Turns copied paths into an ordered entry list. Relative paths start at each copied item's own name (C# `FileBundle`).

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntryPlan {
    pub full_path: PathBuf,
    /// Backslash-separated, starting at the copied item's own name.
    pub relative_path: String,
    pub is_directory: bool,
    pub length: i64,
}

pub struct FileBundle;

impl FileBundle {
    /// Entries (folders first, then files, as C#) and the total bytes. Unreadable items are skipped.
    pub fn plan(paths: &[PathBuf]) -> (Vec<FileEntryPlan>, i64) {
        let mut list = Vec::new();
        for raw in paths {
            let s = raw.to_string_lossy();
            let path = PathBuf::from(s.trim_end_matches(['\\', '/']));
            let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
            let rel = |full: &Path| -> String {
                full.strip_prefix(&parent).unwrap_or(full).to_string_lossy().replace('/', "\\")
            };
            if path.is_dir() {
                let (mut dirs, mut files) = (Vec::new(), Vec::new());
                walk(&path, &mut dirs, &mut files);
                list.push(FileEntryPlan { full_path: path.clone(), relative_path: rel(&path), is_directory: true, length: 0 });
                for d in dirs {
                    list.push(FileEntryPlan { relative_path: rel(&d), full_path: d, is_directory: true, length: 0 });
                }
                for (f, len) in files {
                    list.push(FileEntryPlan { relative_path: rel(&f), full_path: f, is_directory: false, length: len });
                }
            } else if let Some(len) = try_length(&path) {
                list.push(FileEntryPlan { relative_path: rel(&path), full_path: path, is_directory: false, length: len });
            }
        }
        let total = list.iter().map(|e| e.length).sum();
        (list, total)
    }
}

fn try_length(f: &Path) -> Option<i64> {
    fs::metadata(f).ok().filter(|m| m.is_file()).map(|m| m.len() as i64)
}

#[cfg(windows)]
fn is_reparse(m: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    m.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT: links and junctions are not followed
}
#[cfg(not(windows))]
fn is_reparse(m: &fs::Metadata) -> bool {
    m.file_type().is_symlink()
}

/// Everything under `dir` (not `dir` itself), skipping reparse points and anything unreadable.
fn walk(dir: &Path, dirs: &mut Vec<PathBuf>, files: &mut Vec<(PathBuf, i64)>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        if is_reparse(&m) {
            continue;
        }
        if m.is_dir() {
            dirs.push(p.clone());
            walk(&p, dirs, files);
        } else if m.is_file() {
            files.push((p, m.len() as i64));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::temp_dir as temp;

    fn make(base: &Path, rel: &str, content: &str) -> PathBuf {
        let p = base.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, content).unwrap();
        p
    }

    #[test]
    fn plan_folder_includes_nested_files_with_relative_paths() {
        let src = temp("bundle");
        make(&src, "a/b/c.txt", "hello");
        fs::create_dir_all(src.join("a/empty")).unwrap();
        let (entries, _) = FileBundle::plan(&[src.join("a")]);
        let rels: Vec<(&str, bool)> = entries.iter().map(|e| (e.relative_path.as_str(), e.is_directory)).collect();
        for want in [("a", true), ("a\\b", true), ("a\\empty", true), ("a\\b\\c.txt", false)] {
            assert!(rels.contains(&want), "{want:?} in {rels:?}");
        }
        fs::remove_dir_all(src).unwrap();
    }

    #[test]
    fn plan_total_bytes_sums_files() {
        let src = temp("bundle");
        let f1 = make(&src, "x.txt", "12345");
        make(&src, "d/y.txt", "123");
        let (_, total) = FileBundle::plan(&[f1, src.join("d")]);
        assert_eq!(total, 8);
        fs::remove_dir_all(src).unwrap();
    }

    #[test]
    fn plan_korean_names_and_missing_paths() {
        let src = temp("bundle");
        let f = make(&src, "한글폴더/영상 파일.txt", "abc");
        let (entries, total) = FileBundle::plan(&[src.join("한글폴더"), src.join("없는파일.txt"), f]);
        assert_eq!(total, 6);
        assert!(entries.iter().any(|e| e.relative_path == "한글폴더\\영상 파일.txt"));
        assert!(!entries.iter().any(|e| e.relative_path.contains("없는파일")));
        fs::remove_dir_all(src).unwrap();
    }
}
