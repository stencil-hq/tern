//! Looking for a file a link names that is not there ([`Request::Locate`]):
//! files with its name in the project's checkouts
//! ([`stencil_files::locate`]) and what git says became of it
//! ([`stencil_git::fate`]).
//!
//! [`Request::Locate`]: super::wire::Request::Locate

use std::{
	path::Path,
	sync::atomic::AtomicBool,
	time::{Duration, Instant},
};

use stencil_files::{locate, proto::path_string, search::project_root};

use super::wire::{self, Located};

/// How long the checkouts are searched.
const SEARCH_FOR: Duration = Duration::from_secs(5);

/// Where the file a link followed from folder `dir` names may be, when it is
/// not at `path`; `written` is the path as the link writes it.
///
/// Looks in the project holding `dir`, its other worktrees, then the
/// repository `path` itself is in, if another (a folder outside any is not
/// walked: it may be the whole disk). A file git saw move leads, whatever its
/// name is now.
pub fn find(dir: &Path, path: &Path, written: &str, stop: &AtomicBool) -> Located {
	let mut roots = vec![project_root(existing(dir))];
	#[cfg(desktop)]
	let fate = history::ask(&mut roots, path, written, stop);
	let name = if written.is_empty() {
		path_string(path)
	} else {
		written.to_owned()
	};
	// A plain folder, as the home folder, can use up the whole look: last.
	roots.sort_by_key(|root| !matches!(stencil_vcs::detect(root), Ok(Some(_))));
	let (near, capped) = locate::by_name(&roots, &name, stop, Instant::now() + SEARCH_FOR);
	#[cfg(desktop)]
	let (near, deleted) = history::apply(fate, near, stop);
	#[cfg(not(desktop))]
	let deleted = None;
	Located {
		root: roots
			.first()
			.map_or_else(String::new, |root| path_string(root)),
		near: near
			.into_iter()
			.map(|n| wire::Near { path: path_string(&n.path), root: path_string(&n.root) })
			.collect(),
		deleted,
		capped,
	}
}

/// `dir`, or the nearest folder above it that is still there.
fn existing(dir: &Path) -> &Path {
	if dir.is_dir() {
		dir
	} else {
		locate::nearest_dir(dir).unwrap_or(dir)
	}
}

/// What git tells of the missing file; phones run no git.
#[cfg(desktop)]
mod history {
	use std::{
		path::{Path, PathBuf},
		sync::atomic::AtomicBool,
		time::{Duration, Instant},
	};

	use stencil_files::{
		locate::{self, Near},
		proto::path_string,
		search::project_root,
	};
	use stencil_git::{
		GitConfig, Repo,
		fate::{self, Fate},
		read,
	};

	use super::{super::wire::LastVersion, existing};

	/// How long git is asked what became of the file.
	const GIT_FOR: Duration = Duration::from_secs(3);
	/// How long the files found are compared with the one deleted.
	const COMPARE_FOR: Duration = Duration::from_secs(2);

	/// What became of the file at `path`, written as `written`, and the
	/// repository that says so. Adds the other worktrees of the project
	/// `roots` holds, and `path`'s own repository, to `roots`.
	pub(super) fn ask(
		roots: &mut Vec<PathBuf>,
		path: &Path,
		written: &str,
		stop: &AtomicBool,
	) -> Option<(Repo, Fate)> {
		let mut told = None;
		let other = locate::nearest_dir(path).map(project_root);
		let until = Instant::now() + GIT_FOR;
		for root in roots.first().cloned().into_iter().chain(other) {
			let Ok(repo) = Repo::open(&root, GitConfig::default()) else {
				continue;
			};
			for checkout in std::iter::once(root).chain(read::checkouts(&repo).unwrap_or_default()) {
				if !roots.iter().any(|r| same(r, &checkout)) {
					roots.push(checkout);
				}
			}
			if told.is_some() {
				continue;
			}
			let fate = names(&repo.root, path, written)
				.into_iter()
				// The link may start at another folder than the file it names.
				.filter(|rel| repo.root.join(rel).symlink_metadata().is_err())
				.find_map(|rel| fate::of(&repo, &rel, stop, until));
			told = fate.map(|fate| (repo, fate));
		}
		told
	}

	/// Puts where the file moved first in `near`, the files with its name;
	/// else tells its last version. A move git was not told of (a plain `mv`)
	/// is seen by the file's text.
	pub(super) fn apply(
		told: Option<(Repo, Fate)>,
		mut near: Vec<Near>,
		stop: &AtomicBool,
	) -> (Vec<Near>, Option<LastVersion>) {
		match told {
			None => (near, None),
			Some((repo, Fate::Moved(to))) => {
				let moved = Near { path: repo.root.join(to), root: repo.root };
				near.retain(|n| !same(&n.path, &moved.path));
				near.insert(0, moved);
				(near, None)
			},
			Some((repo, Fate::Deleted { path, rev })) => {
				// Another worktree's file is its own, not this one moved.
				let here: Vec<(usize, String)> = near
					.iter()
					.enumerate()
					.filter(|(_, n)| same(&n.root, &repo.root))
					.filter_map(|(at, n)| {
						let rel = n.path.strip_prefix(&n.root).ok()?.to_str()?;
						Some((at, rel.replace('\\', "/")))
					})
					.collect();
				let rels: Vec<&str> = here.iter().map(|(_, rel)| rel.as_str()).collect();
				let until = Instant::now() + COMPARE_FOR;
				if let Some(i) = fate::moved_unstaged(&repo, &path, &rev, &rels, stop, until) {
					near[..=here[i].0].rotate_right(1);
					return (near, None);
				}
				(near, Some(LastVersion { root: path_string(&repo.root), path, rev }))
			},
		}
	}

	/// What the file may be called from the repository at `root`: `path` below
	/// it, and `written`, which agents often start at the project's root.
	fn names(root: &Path, path: &Path, written: &str) -> Vec<String> {
		let real = |p: &Path| -> PathBuf {
			let base = existing(p);
			let rest = p.strip_prefix(base).unwrap_or_else(|_| Path::new(""));
			dunce::canonicalize(base).map_or_else(|_| p.to_path_buf(), |b| b.join(rest))
		};
		let below = real(path)
			.strip_prefix(real(root))
			.ok()
			.and_then(|rel| rel.to_str())
			.map(|rel| rel.replace('\\', "/"));
		let own = written
			.strip_prefix("./")
			.unwrap_or(written)
			.replace('\\', "/");
		let plain = !own.is_empty()
			&& !own.starts_with(['/', '~'])
			&& !own.split('/').any(|part| part == "..");
		let mut names: Vec<String> = below.into_iter().filter(|rel| !rel.is_empty()).collect();
		if plain && !names.contains(&own) {
			names.push(own);
		}
		names
	}

	/// Whether `a` and `b` are the same place, symlinks followed.
	fn same(a: &Path, b: &Path) -> bool {
		a == b || matches!((dunce::canonicalize(a), dunce::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
	}
}

#[cfg(all(test, desktop))]
mod tests {
	use std::{fs, path::PathBuf, process::Command};

	use super::*;

	fn git(dir: &Path, args: &[&str]) {
		let out = Command::new("git")
			.args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
			.args(args)
			.current_dir(dir)
			.output()
			.expect("git runs");
		assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
	}

	fn put(root: &Path, file: &str) {
		let path = root.join(file);
		fs::create_dir_all(path.parent().expect("a parent")).expect("folders");
		fs::write(path, format!("{file}\n").repeat(9)).expect("a file");
	}

	/// `shop` with `files` committed, in a folder of its own.
	fn shop(files: &[&str]) -> (tempfile::TempDir, PathBuf) {
		let dir = tempfile::tempdir().expect("a folder");
		let root = dunce::canonicalize(dir.path())
			.expect("a folder")
			.join("shop");
		fs::create_dir(&root).expect("a folder");
		git(&root, &["init", "-q"]);
		for file in files {
			put(&root, file);
		}
		git(&root, &["add", "-A"]);
		git(&root, &["commit", "-qm", "one"]);
		(dir, root)
	}

	fn look(dir: &Path, written: &str) -> Located {
		find(dir, &dir.join(written), written, &AtomicBool::new(false))
	}

	fn paths(found: &Located) -> Vec<PathBuf> {
		found.near.iter().map(|n| PathBuf::from(&n.path)).collect()
	}

	#[test]
	fn one_several_and_no_match_are_told_best_first() {
		let (_dir, root) = shop(&["src/cart/total.rs", "old/total.rs", "docs/a.md"]);
		assert_eq!(paths(&look(&root, "cart/total.rs")), [
			root.join("src/cart/total.rs"),
			root.join("old/total.rs")
		]);
		let elsewhere = look(&root.join("src"), "docs/a.md");
		assert_eq!(paths(&elsewhere), [root.join("docs/a.md")]);
		assert_eq!(elsewhere.deleted, None, "it is still there");
		let none = look(&root, "src/none.rs");
		assert_eq!((none.near, none.deleted, none.capped), (Vec::new(), None, false));
	}

	#[test]
	fn a_file_only_another_worktree_has_is_found_there() {
		let (_dir, root) = shop(&["a.rs"]);
		let other = root.with_file_name("shop-pay");
		git(&root, &["worktree", "add", "-q", "-b", "pay", other.to_str().expect("UTF-8")]);
		put(&other, "src/pay.rs");
		let found = look(&root, "src/pay.rs");
		assert_eq!(paths(&found), [other.join("src/pay.rs")]);
		assert_eq!(Path::new(&found.near[0].root), other);
	}

	#[test]
	fn git_tells_a_deleted_file_from_a_moved_one() {
		let (_dir, root) = shop(&["src/gone.rs", "src/old.rs"]);
		git(&root, &["rm", "-q", "src/gone.rs"]);
		git(&root, &["mv", "src/old.rs", "new.rs"]);
		git(&root, &["commit", "-qm", "two"]);
		let gone = look(&root, "src/gone.rs");
		assert!(gone.near.is_empty());
		assert_eq!(gone.deleted.map(|d| d.path).as_deref(), Some("src/gone.rs"));
		let moved = look(&root, "src/old.rs");
		assert_eq!((paths(&moved), moved.deleted), (vec![root.join("new.rs")], None));
		// Written from the project's root in a chat working in a folder of it.
		fs::create_dir(root.join("docs")).expect("a folder");
		assert!(look(&root.join("docs"), "src/gone.rs").deleted.is_some());
	}

	#[test]
	fn a_file_moved_without_telling_git_leads_in_place_of_its_last_version() {
		let (_dir, root) = shop(&["src/gone.rs", "lib/src/gone.rs"]);
		fs::create_dir(root.join("new")).expect("a folder");
		fs::rename(root.join("src/gone.rs"), root.join("new/gone.rs")).expect("a move");
		let found = look(&root, "src/gone.rs");
		assert_eq!(paths(&found), [root.join("new/gone.rs"), root.join("lib/src/gone.rs")]);
		assert_eq!(found.deleted, None);
	}

	#[test]
	fn the_same_file_in_another_worktree_is_no_move() {
		// Beside the checkout, and inside it.
		for at in ["../other", ".claude/worktrees/other"] {
			let (_dir, root) = shop(&["src/gone.rs"]);
			git(&root, &["worktree", "add", "-q", "--detach", at]);
			let other = dunce::canonicalize(root.join(at)).expect("the worktree");
			fs::remove_file(root.join("src/gone.rs")).expect("the file");
			let found = look(&root, "src/gone.rs");
			assert_eq!(paths(&found), [other.join("src/gone.rs")], "{at}");
			assert_eq!(Path::new(&found.near[0].root), other);
			assert!(found.deleted.is_some(), "{at}");
		}
	}

	#[test]
	fn a_link_from_a_plain_folder_is_looked_for_in_its_own_project_first() {
		let (_a, root) = shop(&["new/b.rs"]);
		let plain = tempfile::tempdir().expect("a folder");
		put(plain.path(), "b.rs");
		let found = find(plain.path(), &root.join("b.rs"), "b.rs", &AtomicBool::new(false));
		assert_eq!(paths(&found).first(), Some(&root.join("new/b.rs")));
		assert_eq!(found.root, path_string(&root));
	}

	#[test]
	fn a_link_out_of_the_chats_project_is_looked_for_in_its_own() {
		let (_a, here) = shop(&["a.rs"]);
		let (_b, there) = shop(&["src/b.rs"]);
		let path = there.join("lib/b.rs");
		let text = path.to_str().expect("UTF-8");
		let found = find(&here, &path, text, &AtomicBool::new(false));
		assert_eq!(paths(&found), [there.join("src/b.rs")]);
	}
}
