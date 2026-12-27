//! Looking for a file that is not where a link says: the files of a project's
//! checkouts with its name, those that share the most of the end of its path
//! first.
//!
//! The walk is project search's ([`crate::index`]): ignored folders are not
//! entered and `.git` never is; dotfiles count. It ends at [`MAX_PATHS`]
//! paths, at a deadline, or when it is canceled.

use std::{
	path::{Path, PathBuf},
	sync::atomic::{AtomicBool, Ordering::Relaxed},
	time::Instant,
};

use crate::{
	index::{self, BuildEnd, Ignore, PathIndex, WalkOpts},
	proto::{RelPath, join, rel_of},
	search::{MAX_PATHS, ignoring},
};

/// The most files [`by_name`] tells.
pub const MAX_NEAR: usize = 50;

/// A file with the name looked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Near {
	/// Its path.
	pub path: PathBuf,
	/// The checkout it is in: one of the roots searched.
	pub root: PathBuf,
}

/// The files under `roots` named as `path` ends, best first, and whether the
/// search ended at a bound before it saw every file.
///
/// Best shares the most trailing folders with `path`, then matches its case,
/// then is in the earlier root, then has the shorter path. A root that cannot
/// be listed is skipped. A root inside another is searched as itself only, so
/// each file tells the checkout it is in. What leads nowhere (a symlink whose
/// target is gone) or to no file is left out.
pub fn by_name(
	roots: &[PathBuf],
	path: &str,
	cancel: &AtomicBool,
	until: Instant,
) -> (Vec<Near>, bool) {
	let _span = tracing::debug_span!("locate_file", roots = roots.len()).entered();
	let wanted: Vec<&[u8]> = parts(path.as_bytes()).collect();
	if wanted.is_empty() {
		return (Vec::new(), false);
	}
	let stop = AtomicBool::new(false);
	let mut room = MAX_PATHS;
	let mut capped = false;
	let mut hits: Vec<(Rank, Near)> = Vec::new();
	// Git spells its worktrees with symlinks resolved, a pane its folder as
	// it was entered.
	let real: Vec<PathBuf> = roots
		.iter()
		.map(|root| std::fs::canonicalize(root).unwrap_or_else(|_| root.clone()))
		.collect();
	for (nth, root) in roots.iter().enumerate() {
		if room == 0 || cancel.load(Relaxed) || Instant::now() >= until {
			capped = true;
			break;
		}
		let options = WalkOpts { hidden: true, search_ignored: false, cap: room };
		let ignored = ignoring(root);
		let inner: Vec<RelPath> = real
			.iter()
			.filter_map(|other| rel_of(&real[nth], other))
			.filter(|rel| !rel.is_empty())
			.collect();
		let ignore = move || -> Ignore {
			let mut ignored = ignored();
			if inner.is_empty() {
				return ignored;
			}
			let inner = inner.clone();
			Box::new(move |rel, is_dir| {
				(is_dir && inner.iter().any(|root| root == rel)) || ignored(rel, is_dir)
			})
		};
		let mut check = |_: &PathIndex| {
			if cancel.load(Relaxed) || Instant::now() >= until {
				stop.store(true, Relaxed);
			}
		};
		let Ok(built) = index::build(root, options, Some(&ignore), &stop, &mut check) else {
			tracing::debug!(root = %root.display(), "cannot look for a file here");
			continue;
		};
		capped |= built.end != BuildEnd::Complete;
		room -= built.index.len().min(room);
		for i in (0..built.index.len()).filter(|&i| !built.index.is_dir(i)) {
			let rel = built.index.path(i);
			if let Some((shared, exact)) = shared(rel, &wanted) {
				let rank = Rank { shared, exact, nth, len: rel.len() };
				hits.push((rank, Near { path: join(root, rel), root: root.clone() }));
			}
		}
	}
	hits.sort_by(|(a, x), (b, y)| {
		(b.shared, b.exact)
			.cmp(&(a.shared, a.exact))
			.then((a.nth, a.len).cmp(&(b.nth, b.len)))
			.then_with(|| x.path.cmp(&y.path))
	});
	let mut files = hits
		.into_iter()
		.map(|(_, near)| near)
		.filter(|near| near.path.is_file());
	let near = files.by_ref().take(MAX_NEAR).collect();
	capped |= files.next().is_some();
	(near, capped)
}

/// What [`by_name`] orders a file by.
struct Rank {
	/// Trailing path parts it shares with the path looked for.
	shared: usize,
	/// They match in case too.
	exact:  bool,
	/// Its root's place among the roots.
	nth:    usize,
	/// Its relative path's length.
	len:    usize,
}

/// The names in `path`, last first, `.` and `..` left out.
fn parts(path: &[u8]) -> impl Iterator<Item = &[u8]> {
	path
		.rsplit(|&b| b == b'/' || b == b'\\')
		.filter(|part| !matches!(*part, b"" | b"." | b".."))
}

/// How many trailing parts `rel` shares with `wanted` (last first) and whether
/// they match in case; `None` when its name differs.
fn shared(rel: &[u8], wanted: &[&[u8]]) -> Option<(usize, bool)> {
	let mut exact = true;
	let n = rel
		.rsplit(|&b| b == b'/')
		.zip(wanted)
		.take_while(|(a, b)| a.eq_ignore_ascii_case(b))
		.inspect(|(a, b)| exact &= a == *b)
		.count();
	(n > 0).then_some((n, exact))
}

/// The nearest folder holding `path` that exists.
pub fn nearest_dir(path: &Path) -> Option<&Path> {
	path.ancestors().skip(1).find(|dir| dir.is_dir())
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use super::*;

	fn tree(files: &[&str]) -> tempfile::TempDir {
		let dir = tempfile::tempdir().expect("a folder");
		for file in files {
			let path = dir.path().join(file);
			std::fs::create_dir_all(path.parent().expect("a parent")).expect("folders");
			std::fs::write(path, "").expect("a file");
		}
		dir
	}

	fn found(roots: &[&Path], path: &str) -> Vec<PathBuf> {
		let roots: Vec<PathBuf> = roots.iter().map(|r| r.to_path_buf()).collect();
		let until = Instant::now() + Duration::from_secs(30);
		by_name(&roots, path, &AtomicBool::new(false), until)
			.0
			.into_iter()
			.map(|near| near.path)
			.collect()
	}

	#[test]
	fn the_longest_shared_ending_leads_then_the_earlier_checkout() {
		let here = tree(&["a/mod.rs", "ui/cart/mod.rs", "cart/other.rs", "deep/er/mod.rs"]);
		let other = tree(&["src/cart/mod.rs"]);
		let (h, o) = (here.path(), other.path());
		assert_eq!(found(&[h, o], "src/cart/mod.rs"), [
			o.join("src/cart/mod.rs"),
			h.join("ui/cart/mod.rs"),
			h.join("a/mod.rs"),
			h.join("deep/er/mod.rs"),
		]);
		assert!(found(&[h, o], "src/cart/gone.rs").is_empty());
	}

	#[cfg(unix)]
	#[test]
	fn a_link_that_leads_nowhere_is_no_match() {
		use std::os::unix::fs::symlink;

		let dir = tree(&["docs/AGENTS.md"]);
		let root = dir.path();
		symlink("AGENTS.md", root.join("CLAUDE.md")).expect("a link to nothing");
		assert!(found(&[root], "CLAUDE.md").is_empty());
		symlink("AGENTS.md", root.join("docs/CLAUDE.md")).expect("a link to a file");
		assert_eq!(found(&[root], "CLAUDE.md"), [root.join("docs/CLAUDE.md")]);
	}

	#[cfg(unix)]
	#[test]
	fn a_file_of_a_checkout_inside_another_is_told_once_as_its_own() {
		let dir = tree(&["shop/a.rs", "shop/trees/x/a.rs"]);
		let real = std::fs::canonicalize(dir.path()).expect("a folder");
		// The pane entered the outer one through a symlink.
		let shop = real.join("entered");
		std::os::unix::fs::symlink("shop", &shop).expect("a link");
		let inner = real.join("shop/trees/x");
		let until = Instant::now() + Duration::from_secs(30);
		let (near, _) =
			by_name(&[shop.clone(), inner.clone()], "a.rs", &AtomicBool::new(false), until);
		assert_eq!(near, [Near { path: shop.join("a.rs"), root: shop }, Near {
			path: inner.join("a.rs"),
			root: inner,
		}]);
	}

	#[test]
	fn ignored_folders_are_not_entered_and_dotfiles_count() {
		let dir = tree(&["node_modules/x/ci.yml", ".github/ci.yml", ".gitignore"]);
		std::fs::write(dir.path().join(".gitignore"), "node_modules\n").expect("a file");
		let made = std::process::Command::new("git")
			.args(["init", "-q"])
			.current_dir(dir.path())
			.status()
			.expect("git runs");
		assert!(made.success());
		assert_eq!(found(&[dir.path()], "ci.yml"), [dir.path().join(".github/ci.yml")]);
	}

	#[test]
	fn a_search_past_its_deadline_or_canceled_says_it_is_partial() {
		let dir = tree(&["a.rs"]);
		let roots = [dir.path().to_path_buf()];
		let late = by_name(&roots, "a.rs", &AtomicBool::new(false), Instant::now());
		assert_eq!(late, (Vec::new(), true));
		let until = Instant::now() + Duration::from_secs(30);
		assert_eq!(by_name(&roots, "a.rs", &AtomicBool::new(true), until), (Vec::new(), true));
	}
}
