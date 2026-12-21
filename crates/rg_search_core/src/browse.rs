//! One-level folder listing that previews the scope of a search.
//!
//! Browse mode deliberately reuses the search walker's hidden/gitignore rules
//! and file filters. Include/exclude globs apply to files only; the File name
//! filter applies to both files and folders so typing in the pane can narrow
//! the whole listing. Hidden/gitignore rules still apply to both.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use ignore::overrides::Override;
use ignore::WalkBuilder;

use crate::binary::is_binary_file;
use crate::error::SearchError;
use crate::options::CaseMode;
use crate::search::{build_glob_overrides, configure_walk_builder, FileNameFilter};

/// Inputs for listing one folder.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BrowseOptions {
    pub root: PathBuf,
    pub file_name: String,
    pub fuzzy_file_names: bool,
    pub include_globs: String,
    pub exclude_globs: String,
    pub search_hidden: bool,
    pub respect_gitignore: bool,
    /// Whether the desktop search filter excludes binary files. The listing
    /// still returns binary files (marked by [`BrowseEntry::binary`]) so the UI
    /// can show them dimmed while still allowing them to be opened; only
    /// content search skips them.
    pub exclude_binary: bool,
    /// Case mode used by fuzzy file-name matching, matching search behavior.
    pub case_mode: CaseMode,
}

/// One direct child of the browsed folder.
#[derive(Clone, Debug)]
pub struct BrowseEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    /// True when the shared desktop filter classifies this file as binary.
    /// Folders are never marked binary.
    pub binary: bool,
    pub modified: Option<SystemTime>,
    /// `None` for directories; no folder sizes are computed.
    pub size: Option<u64>,
}

/// A completed one-level listing. `errors` counts children that could not be
/// inspected without discarding the rest of the listing.
#[derive(Clone, Debug, Default)]
pub struct BrowseListing {
    pub entries: Vec<BrowseEntry>,
    pub errors: u64,
}

/// A validated folder listing plan. The work runs off the UI thread.
pub struct BrowsePlan {
    root: PathBuf,
    overrides: Option<Override>,
    file_name_filter: FileNameFilter,
    search_hidden: bool,
    respect_gitignore: bool,
}

impl BrowsePlan {
    pub fn new(options: BrowseOptions) -> Result<BrowsePlan, SearchError> {
        match fs::metadata(&options.root) {
            Ok(metadata) => {
                if !metadata.is_dir() {
                    return Err(SearchError::NotADirectory(options.root));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(SearchError::RootNotFound(options.root));
            }
            Err(err) => return Err(SearchError::file_io(&options.root, err)),
        }

        let overrides = build_glob_overrides(
            &options.root,
            &options.include_globs,
            &options.exclude_globs,
        )?;
        let file_name_filter = FileNameFilter::new(
            &options.file_name,
            options.fuzzy_file_names,
            options.case_mode,
        )?;

        Ok(BrowsePlan {
            root: options.root,
            overrides,
            file_name_filter,
            search_hidden: options.search_hidden,
            respect_gitignore: options.respect_gitignore,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// List direct children. The recursive flag is never set, so only the
    /// immediate folder contents are inspected.
    pub fn list(&self, cancel: &AtomicBool) -> BrowseListing {
        let mut listing = BrowseListing::default();
        let mut builder = WalkBuilder::new(&self.root);
        builder.max_depth(Some(1));
        let walk =
            configure_walk_builder(builder, self.search_hidden, self.respect_gitignore, None)
                .build();

        for entry in walk {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    listing.errors += 1;
                    continue;
                }
            };
            if entry.depth() == 0 {
                continue;
            }
            let Some(file_type) = entry.file_type() else {
                listing.errors += 1;
                continue;
            };
            let is_dir = file_type.is_dir();
            if !is_dir && !file_type.is_file() {
                continue;
            }

            let path = entry.path();
            let file_name = entry.file_name().to_string_lossy().into_owned();
            let mut binary = false;
            if !is_dir {
                if let Some(overrides) = &self.overrides {
                    if overrides.matched(path, false).is_ignore() {
                        continue;
                    }
                }
            }
            // The File name query narrows the whole Browse listing, including
            // folders, so type-to-filter in the table behaves consistently
            // with the File name field.
            let relative = path.strip_prefix(&self.root).unwrap_or(path);
            if !self.file_name_filter.matches(relative, &file_name) {
                continue;
            }
            if !is_dir {
                // Binary files stay in the listing so the UI can present them
                // as dimmed rows while they remain outside search scope.
                binary = is_binary_file(path);
            }

            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(_) => {
                    listing.errors += 1;
                    continue;
                }
            };
            listing.entries.push(BrowseEntry {
                path: path.to_path_buf(),
                name: file_name,
                is_dir,
                binary,
                modified: metadata.modified().ok(),
                size: (!is_dir).then_some(metadata.len()),
            });
        }

        listing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn options(root: &Path) -> BrowseOptions {
        BrowseOptions {
            root: root.to_path_buf(),
            file_name: String::new(),
            fuzzy_file_names: false,
            include_globs: String::new(),
            exclude_globs: String::new(),
            search_hidden: false,
            respect_gitignore: true,
            exclude_binary: false,
            case_mode: CaseMode::Smart,
        }
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    fn names(listing: &BrowseListing) -> Vec<String> {
        let mut names: Vec<String> = listing.entries.iter().map(|e| e.name.clone()).collect();
        names.sort();
        names
    }

    #[test]
    fn lists_only_direct_children_with_metadata() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("top.txt"), "top");
        write(&dir.path().join("sub").join("nested.txt"), "nested");

        let plan = BrowsePlan::new(options(dir.path())).unwrap();
        let listing = plan.list(&AtomicBool::new(false));
        assert_eq!(listing.errors, 0);
        assert_eq!(names(&listing), vec!["sub", "top.txt"]);

        let top = listing
            .entries
            .iter()
            .find(|entry| entry.name == "top.txt")
            .unwrap();
        assert!(!top.is_dir);
        assert_eq!(top.size, Some(3));
        assert!(top.modified.is_some());

        let sub = listing
            .entries
            .iter()
            .find(|entry| entry.name == "sub")
            .unwrap();
        assert!(sub.is_dir);
        assert_eq!(sub.size, None);
        assert!(sub.modified.is_some());
    }

    #[test]
    fn globs_filter_files_but_keep_folders_visible() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("keep.rs"), "");
        write(&dir.path().join("skip.txt"), "");
        write(&dir.path().join("target").join("inner.rs"), "");

        let mut opts = options(dir.path());
        opts.include_globs = "*.rs".to_string();
        opts.exclude_globs = "target".to_string();
        let listing = BrowsePlan::new(opts).unwrap().list(&AtomicBool::new(false));
        assert_eq!(names(&listing), vec!["keep.rs", "target"]);
    }

    #[test]
    fn binary_filter_marks_binary_files_without_hiding_them() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("book.pdf"), "%PDF-1.7 with no NUL");
        write(&dir.path().join("notes.txt"), "plain text");
        write(&dir.path().join("blob"), "has\0NUL");
        write(&dir.path().join("sub").join("nested.txt"), "nested");

        let mut opts = options(dir.path());
        opts.exclude_binary = true;
        let listing = BrowsePlan::new(opts.clone())
            .unwrap()
            .list(&AtomicBool::new(false));
        assert_eq!(
            names(&listing),
            vec!["blob", "book.pdf", "notes.txt", "sub"]
        );
        let binary = |name: &str| {
            listing
                .entries
                .iter()
                .find(|entry| entry.name == name)
                .unwrap()
                .binary
        };
        assert!(binary("blob"), "NUL-sniffed binary should be marked");
        assert!(
            binary("book.pdf"),
            "known binary extension should be marked"
        );
        assert!(!binary("notes.txt"));
        assert!(!binary("sub"), "folders are never binary");

        opts.exclude_binary = false;
        let listing = BrowsePlan::new(opts).unwrap().list(&AtomicBool::new(false));
        assert_eq!(
            names(&listing),
            vec!["blob", "book.pdf", "notes.txt", "sub"]
        );
        assert!(
            listing
                .entries
                .iter()
                .find(|entry| entry.name == "book.pdf")
                .unwrap()
                .binary
        );
    }

    #[test]
    fn filename_filter_matches_files_and_folders() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("readme.md"), "");
        write(&dir.path().join("main.rs"), "");
        write(&dir.path().join("docs").join("guide.md"), "");

        let mut opts = options(dir.path());
        opts.file_name = "*.md".to_string();
        let listing = BrowsePlan::new(opts.clone())
            .unwrap()
            .list(&AtomicBool::new(false));
        assert_eq!(names(&listing), vec!["readme.md"]);

        opts.file_name = "docs".to_string();
        let listing = BrowsePlan::new(opts).unwrap().list(&AtomicBool::new(false));
        assert_eq!(names(&listing), vec!["docs"]);
    }

    #[test]
    fn hidden_and_gitignored_items_follow_search_rules() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("visible.txt"), "");
        write(&dir.path().join(".hidden.txt"), "");
        write(&dir.path().join(".hidden-dir").join("x.txt"), "");
        write(
            &dir.path().join(".gitignore"),
            "ignored.txt\nignored-dir/\n",
        );
        write(&dir.path().join("ignored.txt"), "");
        write(&dir.path().join("ignored-dir").join("x.txt"), "");

        let plan = BrowsePlan::new(options(dir.path())).unwrap();
        let listing = plan.list(&AtomicBool::new(false));
        assert_eq!(names(&listing), vec!["visible.txt"]);

        let mut opts = options(dir.path());
        opts.search_hidden = true;
        let listing = BrowsePlan::new(opts).unwrap().list(&AtomicBool::new(false));
        assert_eq!(
            names(&listing),
            vec![".gitignore", ".hidden-dir", ".hidden.txt", "visible.txt"]
        );

        let mut opts = options(dir.path());
        opts.respect_gitignore = false;
        opts.search_hidden = true;
        let listing = BrowsePlan::new(opts).unwrap().list(&AtomicBool::new(false));
        assert_eq!(
            names(&listing),
            vec![
                ".gitignore",
                ".hidden-dir",
                ".hidden.txt",
                "ignored-dir",
                "ignored.txt",
                "visible.txt"
            ]
        );
    }

    #[test]
    fn invalid_filters_and_roots_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut opts = options(dir.path());
        opts.include_globs = "[".to_string();
        assert!(matches!(
            BrowsePlan::new(opts),
            Err(SearchError::InvalidGlob { .. })
        ));

        let missing = dir.path().join("missing");
        assert!(matches!(
            BrowsePlan::new(options(&missing)),
            Err(SearchError::RootNotFound(_))
        ));

        let file = dir.path().join("file.txt");
        write(&file, "x");
        assert!(matches!(
            BrowsePlan::new(options(&file)),
            Err(SearchError::NotADirectory(_))
        ));
    }
}
