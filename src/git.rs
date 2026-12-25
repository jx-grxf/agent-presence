//! The little that is needed from git, read straight from its files: no subprocess, and
//! cheap enough for every tick.

use std::path::{Component, Path, PathBuf};

pub struct Checkout {
    head: PathBuf,
    /// Root of the main checkout. For a linked worktree that is a different directory,
    /// often nowhere near it.
    pub main_root: Option<PathBuf>,
}

impl Checkout {
    /// The checkout `dir` is in, if any.
    pub fn containing(dir: &Path) -> Option<Self> {
        dir.ancestors().find_map(Self::at)
    }

    fn at(root: &Path) -> Option<Self> {
        let dot_git = root.join(".git");
        if dot_git.is_dir() {
            return Some(Self {
                head: dot_git.join("HEAD"),
                main_root: Some(root.to_path_buf()),
            });
        }
        // In a worktree or submodule `.git` is a file that names the real directory.
        let text = std::fs::read_to_string(&dot_git).ok()?;
        let git_dir = root.join(text.trim().strip_prefix("gitdir:")?.trim());
        // Only worktrees have `commondir`, usually `../..`: the main checkout's `.git`.
        let main_root = std::fs::read_to_string(git_dir.join("commondir"))
            .ok()
            .and_then(|common| {
                let common = without_dots(&git_dir.join(common.trim()));
                common.parent().map(Path::to_path_buf)
            });
        Some(Self {
            head: git_dir.join("HEAD"),
            main_root,
        })
    }

    /// The branch, or `None` on a detached head.
    pub fn branch(&self) -> Option<String> {
        let head = std::fs::read_to_string(&self.head).ok()?;
        let branch = head.trim().strip_prefix("ref: refs/heads/")?;
        (!branch.is_empty()).then(|| branch.to_string())
    }
}

/// Resolve `..` by name. `canonicalize` would also turn the path into a spelling that no
/// longer matches what the user wrote in `hidden_paths`, most visibly on Windows.
fn without_dots(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        if part == Component::ParentDir {
            out.pop();
        } else {
            out.push(part);
        }
    }
    out
}
