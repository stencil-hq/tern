//! How the window names a pane's directory where it says where the pane is
//! (pane headers, the status line, the tab bar, a composer's place chip),
//! as omp's status line names its own:
//!
//! - in a linked git worktree: the project it belongs to (`stencil`), then the
//!   worktree's directory unless it is the branch's name
//!   (`stencil/fix-scroll`), then any subdirectory;
//! - under a scratch root (`/tmp`, `/var/tmp`, the system's temporary
//!   directory, `~/tmp`): the path below it, under a plain folder (a trash
//!   glyph in a status bar reads as a delete button; the tooltip's whole path
//!   says where it is);
//! - under a projects root (`~/Projects`, `~/repos`, `/work`): the path below
//!   it;
//! - anywhere else: the path with the home directory as `~`.
//!
//! A root itself keeps its whole path (`/tmp`, `/work`), and tooltips the
//! whole path ([`Place::path`]). Other locations (files, pickers, dialogs)
//! read as [`super::display_path`] has them.

use std::{
	path::{Path, PathBuf},
	sync::LazyLock,
};

use stencil_filetype::FileType;
use tern_icons::Icon;

use super::tilde;
use crate::gitinfo::{Checkout, Worktree};

/// A pane's directory as the window names it ([`super::Session::place`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
	/// What the window shows: `stencil`, `scratch-1/logs`, `~/notes`, `/etc`.
	pub label: String,
	/// The whole path, `~`-abbreviated: the tooltip.
	pub path:  String,
	/// What kind of directory it is: a folder (scratch directories
	/// too) or a linked worktree ([`Icon::Tree`]).
	pub icon:  Icon,
}

/// One pane's formatted place and the inputs that determine it.
pub(super) struct Cached {
	dir:      PathBuf,
	home:     PathBuf,
	worktree: Option<(Worktree, Option<String>)>,
	place:    Place,
}

impl Cached {
	/// Reuses the pane's place until its directory, home or linked worktree
	/// changes.
	pub(super) fn get(
		cache: &mut Option<Self>,
		dir: &Path,
		home: &Path,
		git: Option<&Checkout>,
	) -> Place {
		let linked = git.and_then(|g| Some((g.worktree.as_ref()?, g.summary.branch.as_deref())));
		if let Some(cached) = cache.as_ref()
			&& cached.dir.as_os_str() == dir.as_os_str()
			&& cached.home.as_os_str() == home.as_os_str()
			&& cached
				.worktree
				.as_ref()
				.map(|(tree, branch)| (tree, branch.as_deref()))
				== linked
		{
			return cached.place.clone();
		}
		let place = Place::of(dir, home, git);
		*cache = Some(Self {
			dir:      dir.to_owned(),
			home:     home.to_owned(),
			worktree: linked.map(|(tree, branch)| (tree.clone(), branch.map(str::to_owned))),
			place:    place.clone(),
		});
		place
	}
}

/// The scratch roots other than `~/tmp`: the system's temporary directory
/// and the usual ones of the platform.
static SCRATCH: LazyLock<Vec<PathBuf>> = LazyLock::new(|| {
	let mut roots = Vec::new();
	// A browser tab has no filesystem; the daemon's machine has the rest.
	#[cfg(native)]
	roots.push(std::env::temp_dir());
	if cfg!(windows) {
		roots.extend(
			["TEMP", "TMP"]
				.into_iter()
				.filter_map(std::env::var_os)
				.map(PathBuf::from),
		);
		if let Some(root) = std::env::var_os("SystemRoot") {
			roots.push(Path::new(&root).join("Temp"));
		}
	} else {
		roots.extend(["/tmp", "/var/tmp"].map(PathBuf::from));
		if cfg!(target_os = "macos") {
			roots.extend(["/private/tmp", "/private/var/tmp"].map(PathBuf::from));
		}
	}
	roots.sort();
	roots.dedup();
	roots
});

/// The projects root outside the home directory.
const PROJECTS: &str = "/work";

/// The projects roots in the home directory.
const HOME_PROJECTS: [&str; 2] = ["Projects", "repos"];

impl Place {
	/// The place of `dir` for a user whose home is `home`; `git` is what its
	/// checkout shows, once read.
	pub fn of(dir: &Path, home: &Path, git: Option<&Checkout>) -> Self {
		let path = tilde(dir, home);
		if let Some(label) = git.and_then(|git| worktree(dir, git)) {
			return Self { label, path, icon: Icon::Tree };
		}
		let in_home = |root: &str| dir.strip_prefix(home).ok()?.strip_prefix(root).ok();
		// What lies in the home is placed by the home, also when the home
		// itself lies under a temporary directory (a headless session's).
		let scratch = if dir.starts_with(home) {
			in_home("tmp")
		} else {
			SCRATCH.iter().find_map(|root| dir.strip_prefix(root).ok())
		};
		if let Some(rest) = scratch {
			let label = below(rest).unwrap_or_else(|| path.clone());
			return Self { label, path, icon: Icon::Folder };
		}
		let label = dir
			.strip_prefix(PROJECTS)
			.ok()
			.or_else(|| HOME_PROJECTS.into_iter().find_map(in_home))
			.and_then(below)
			.unwrap_or_else(|| path.clone());
		Self { label, path, icon: Icon::Folder }
	}
}

/// Which block kind a file path opens as by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetKind {
	/// Profile (`.cpuprofile`, `.pprof`, `.pb.gz`, `.speedscope.json`,
	/// `.trace.json`, `.chrome.json`, `.folded`, `.perf`, or a content-sniffed
	/// JSON profile) opened in a profiler block.
	Profile,
	/// Database or data file that opens in a SQLite block on every platform.
	Sqlite,
	/// Text table that can open inline on the phone.
	TextTable,
	/// DB4S project whose contents name the database.
	Project,
	/// Jupyter notebook (`.ipynb`) opened in a notebook block.
	Notebook,
	/// Plain, source, or Markdown file opened in a file block.
	File,
}

/// Default block policy for a file on its owning host. A missing file has
/// no header; an empty regular file has an empty one.
pub(crate) fn target_for_head(
	path: &Path,
	ty: Option<FileType>,
	head: Option<&[u8]>,
	has_line: bool,
	mode: Option<stencil_code::Mode>,
	settings: &crate::settings::Settings,
) -> TargetKind {
	use stencil_code::Mode;
	use stencil_db::format;

	let named = FileType::from_path(path);
	// An OLE workbook header can identify a table even when the generic
	// catalog had only a misleading name to go on.
	let format = format::for_head(ty, head.unwrap_or_default());
	if let Some(format) = format {
		let primary = format.types()[0];
		if !primary.is_text() {
			return TargetKind::Sqlite;
		}
		if has_line || head.is_none() {
			return TargetKind::File;
		}
		// The JSON readers need the original bytes as UTF-8. The prefix
		// can stop halfway through a code point, but cannot contain a bad one.
		if matches!(primary, FileType::Jsonl | FileType::Json | FileType::Har)
			&& head.is_some_and(|h| {
				stencil_filetype::sniff_binary(h)
					|| std::str::from_utf8(h).is_err_and(|err| err.error_len().is_some())
			}) {
			return TargetKind::File;
		}
		// Table uses a different block. Only an existing text table can
		// opt in or out; binary headers and source links take precedence.
		return match mode {
			Some(Mode::Text | Mode::Source | Mode::Outline | Mode::Hex) => TargetKind::File,
			Some(Mode::Table) if matches!(primary, FileType::Jsonl | FileType::Json) => {
				TargetKind::Sqlite
			},
			_ if primary != FileType::Jsonl => TargetKind::TextTable,
			_ if settings.sqlite.configured_name(path) => TargetKind::Sqlite,
			_ => TargetKind::File,
		};
	}
	if ty.is_some_and(FileType::is_profile) {
		return if has_line && !named.is_some_and(FileType::is_profile) {
			TargetKind::File
		} else {
			TargetKind::Profile
		};
	}
	if ty == Some(FileType::Ipynb) {
		return TargetKind::Notebook;
	}
	if ty == Some(FileType::Sqbpro) {
		return TargetKind::Project;
	}
	if ty == named && settings.sqlite.configured_name(path) {
		return TargetKind::Sqlite;
	}
	TargetKind::File
}

/// Detached `tern open` runs on the file's machine, off the window thread.
#[cfg(native)]
pub fn classify_target(
	path: &Path,
	has_line: bool,
	settings: &crate::settings::Settings,
) -> TargetKind {
	use std::io::{ErrorKind, Read as _};

	let mut buf = [0; stencil_filetype::HEAD_BYTES];
	let head = match crate::files::disk::open_read(path) {
		Ok(mut file) if file.metadata().is_ok_and(|m| m.is_file()) => {
			let mut n = 0;
			while n < buf.len() {
				match file.read(&mut buf[n..]) {
					Ok(0) => break,
					Ok(read) => n += read,
					Err(e) if e.kind() == ErrorKind::Interrupted => continue,
					Err(_) => return TargetKind::File,
				}
			}
			Some(&buf[..n])
		},
		Err(e) if e.kind() == ErrorKind::NotFound => None,
		_ => return TargetKind::File,
	};
	let ty = FileType::detect(path, None, head.unwrap_or_default());
	target_for_head(path, ty, head, has_line, settings.files.file_mode(path), settings)
}

/// The path `rest` below a root, `None` for the root itself.
fn below(rest: &Path) -> Option<String> {
	(!rest.is_empty()).then(|| rest.display().to_string())
}

/// `dir`'s label in the linked worktree `git` names; `None` in a primary
/// checkout, or when `dir` isn't spelled under the worktree's root.
fn worktree(dir: &Path, git: &Checkout) -> Option<String> {
	let tree = git.worktree.as_ref()?;
	let rest = dir.strip_prefix(&tree.root).ok()?;
	let primary = tree.primary.file_name()?.to_string_lossy();
	let project = primary.strip_suffix(".git").unwrap_or(&primary);
	if project.is_empty() {
		return None;
	}
	let mut label = project.to_owned();
	let name = tree.root.file_name()?.to_string_lossy();
	if git.summary.branch.as_deref() != Some(&*name) {
		label.push('/');
		label.push_str(&name);
	}
	if let Some(rest) = below(rest) {
		label.push('/');
		label.push_str(&rest);
	}
	Some(label)
}

#[cfg(all(test, unix))]
mod tests {
	use super::*;
	use crate::gitinfo::{Summary, Worktree};

	const HOME: &str = "/Users/me";

	/// `dir`'s label and icon, outside any checkout.
	fn plain(dir: &str) -> (String, Icon) {
		let p = Place::of(Path::new(dir), Path::new(HOME), None);
		(p.label, p.icon)
	}

	/// `dir`'s label and icon in worktree `root` of `primary` on `branch`.
	fn linked(dir: &str, root: &str, primary: &str, branch: Option<&str>) -> (String, Icon) {
		let git = Checkout {
			summary:  Summary { branch: branch.map(str::to_owned), ..Summary::default() },
			worktree: Some(Worktree {
				root:                root.into(),
				primary:             primary.into(),
				#[cfg(desktop)]
				omp:                 false,
			}),
		};
		let p = Place::of(Path::new(dir), Path::new(HOME), Some(&git));
		(p.label, p.icon)
	}

	#[test]
	fn projects_roots_drop_away_but_a_root_itself_reads_whole() {
		let folder = |s: &str| (s.to_owned(), Icon::Folder);
		assert_eq!(plain("/work/stencil"), folder("stencil"));
		assert_eq!(plain("/work/stencil/crates/ui"), folder("stencil/crates/ui"));
		assert_eq!(plain("/work"), folder("/work"));
		assert_eq!(plain("/workshop/x"), folder("/workshop/x"), "a sibling's prefix is no root");
		assert_eq!(plain("/Users/me/Projects/app"), folder("app"));
		assert_eq!(plain("/Users/me/Projects"), folder("~/Projects"));
		assert_eq!(plain("/Users/me/repos/app"), folder("app"));
		assert_eq!(plain("/Users/me/notes"), folder("~/notes"));
		assert_eq!(plain("/Users/me"), folder("~"));
		assert_eq!(plain("/etc"), folder("/etc"));
	}

	#[test]
	fn scratch_roots_drop_away_behind_a_plain_folder() {
		let trash = |s: &str| (s.to_owned(), Icon::Folder);
		assert_eq!(plain("/tmp/scratch-1"), trash("scratch-1"));
		assert_eq!(plain("/var/tmp/x/logs"), trash("x/logs"));
		assert_eq!(plain("/Users/me/tmp/try"), trash("try"));
		assert_eq!(plain("/tmp"), trash("/tmp"));
		let p = Place::of(Path::new("/Users/me/tmp/try"), Path::new(HOME), None);
		assert_eq!(p.path, "~/tmp/try", "the tooltip keeps the whole path");
	}

	#[test]
	fn a_linked_worktree_reads_as_its_project_naming_the_tree_only_off_its_branch() {
		let root = "/work/.tree/stencil/fix-scroll";
		let tree = |s: &str| (s.to_owned(), Icon::Tree);
		assert_eq!(linked(root, root, "/work/stencil", Some("fix-scroll")), tree("stencil"));
		assert_eq!(linked(root, root, "/work/stencil", Some("main")), tree("stencil/fix-scroll"));
		assert_eq!(linked(root, root, "/work/stencil", None), tree("stencil/fix-scroll"));
		assert_eq!(
			linked(&format!("{root}/crates/ui"), root, "/work/stencil", Some("fix-scroll")),
			tree("stencil/crates/ui")
		);
		assert_eq!(linked("/tmp/wt", "/tmp/wt", "/srv/repo.git", Some("wt")), tree("repo"));
		// Spelled through a link outside the root: the plain rules hold.
		assert_eq!(
			linked("/work/alias", root, "/work/stencil", Some("fix-scroll")),
			("alias".to_owned(), Icon::Folder)
		);
	}
}

#[cfg(all(test, native))]
mod target_tests {
	use super::*;
	use crate::settings::Settings;

	#[test]
	fn the_last_table_or_text_choice_only_applies_to_compatible_contents() {
		let mut settings = Settings::default();
		let dir = tempfile::tempdir().unwrap();
		let csv = dir.path().join("report.csv");
		let events = dir.path().join("events.ndjson");
		std::fs::write(&csv, "id,name\n1,Ada\n").unwrap();
		std::fs::write(&events, "{\"id\":1}\n").unwrap();
		settings
			.files
			.view_modes
			.insert("csv".into(), "text".into());
		settings
			.files
			.view_modes
			.insert("jsonl".into(), "table".into());
		assert_eq!(classify_target(&csv, false, &settings), TargetKind::File);
		assert_eq!(classify_target(&events, false, &settings), TargetKind::Sqlite);
		assert_eq!(classify_target(&events, true, &settings), TargetKind::File);
		for bytes in [b"\xff\xfe{\0}\0".as_slice(), b"\xfe\xff\0{\0}", b"{\"name\":\"caf\xe9\"}\n"] {
			std::fs::write(&events, bytes).unwrap();
			assert_eq!(classify_target(&events, false, &settings), TargetKind::File);
		}
		std::fs::write(&csv, b"SQLite format 3\0and the rest").unwrap();
		assert_eq!(classify_target(&csv, false, &settings), TargetKind::Sqlite);
	}

	#[test]
	fn profiles_and_notebooks_are_recognized_by_extension_case_insensitively() {
		assert_eq!(
			classify_target(Path::new("x.cpuprofile"), false, &Settings::default()),
			TargetKind::Profile
		);
		assert_eq!(
			classify_target(Path::new("x.CPUPROFILE"), false, &Settings::default()),
			TargetKind::Profile
		);
		assert_eq!(
			classify_target(Path::new("x.ipynb"), false, &Settings::default()),
			TargetKind::Notebook
		);
		assert_eq!(
			classify_target(Path::new("x.IPYNB"), false, &Settings::default()),
			TargetKind::Notebook
		);
	}

	#[test]
	fn sqlite_files_open_as_sqlite() {
		assert_eq!(
			classify_target(Path::new("x.sqlite"), false, &Settings::default()),
			TargetKind::Sqlite
		);
		assert_eq!(
			classify_target(Path::new("x.db"), false, &Settings::default()),
			TargetKind::Sqlite
		);
		assert_eq!(
			classify_target(Path::new("x.sqbpro"), false, &Settings::default()),
			TargetKind::Project
		);
	}

	#[test]
	fn csv_files_open_as_sqlite_but_as_file_with_a_line() {
		let dir = tempfile::tempdir().expect("temp dir");
		let path = dir.path().join("data.csv");
		std::fs::write(&path, "a,b\n1,2\n").expect("writes csv");
		assert_eq!(classify_target(&path, false, &Settings::default()), TargetKind::TextTable);
		assert_eq!(classify_target(&path, true, &Settings::default()), TargetKind::File);
		let missing = dir.path().join("missing.csv");
		assert_eq!(classify_target(&missing, false, &Settings::default()), TargetKind::File);
	}

	#[test]
	fn plain_and_source_files_open_as_file() {
		assert_eq!(classify_target(Path::new("x.rs"), false, &Settings::default()), TargetKind::File);
		assert_eq!(classify_target(Path::new("x.md"), false, &Settings::default()), TargetKind::File);
		assert_eq!(
			classify_target(Path::new("package.json"), false, &Settings::default()),
			TargetKind::File
		);
		assert_eq!(
			classify_target(Path::new("archive.gz"), false, &Settings::default()),
			TargetKind::File
		);
	}

	#[test]
	fn all_profile_extensions_and_compound_suffixes_route_to_profile() {
		let settings = Settings::default();
		for name in [
			"cpu.pprof",
			"cpu.PPROF",
			"cpu.pb.gz",
			"CPU.PB.GZ",
			"app.speedscope.json",
			"app.SPEEDSCOPE.JSON",
			"run.trace.json",
			"run.chrome.json",
			"stacks.folded",
			"out.perf",
			"out.perf.txt",
		] {
			let p = Path::new(name);
			assert_eq!(classify_target(p, false, &settings), TargetKind::Profile, "{name}");
		}
	}

	#[test]
	fn content_sniffed_json_profiles_route_to_profile_while_ordinary_json_stays_file() {
		let settings = Settings::default();
		let dir = tempfile::tempdir().expect("temp dir");

		let plain = dir.path().join("package.json");
		std::fs::write(&plain, r#"{"name": "tern", "version": "1.0.0"}"#).expect("plain json");
		assert_eq!(classify_target(&plain, false, &settings), TargetKind::File);

		let plain_arr = dir.path().join("items.json");
		std::fs::write(&plain_arr, r#"[{"id": 1, "name": "a"}]"#).expect("table array");
		assert_eq!(classify_target(&plain_arr, false, &settings), TargetKind::TextTable);

		let scalar_arr = dir.path().join("numbers.json");
		std::fs::write(&scalar_arr, "[1, 2, 3]").expect("scalar array");
		assert_eq!(classify_target(&scalar_arr, false, &settings), TargetKind::File);

		let chrome_obj = dir.path().join("trace.json");
		std::fs::write(
			&chrome_obj,
			r#"{"traceEvents": [{"name": "a", "ph": "X", "ts": 1, "dur": 2}]}"#,
		)
		.expect("chrome trace object");
		assert_eq!(classify_target(&chrome_obj, false, &settings), TargetKind::Profile);
		assert_eq!(classify_target(&chrome_obj, true, &settings), TargetKind::File);

		let chrome_arr = dir.path().join("events.csv");
		std::fs::write(
			&chrome_arr,
			r#"[{"name": "a", "ph": "X", "ts": 10, "dur": 5, "pid": 1, "tid": 1}]"#,
		)
		.expect("chrome trace array");
		assert_eq!(classify_target(&chrome_arr, false, &settings), TargetKind::Profile);
		assert_eq!(classify_target(&chrome_arr, true, &settings), TargetKind::File);

		let wrong_profile = dir.path().join("image.cpuprofile");
		std::fs::write(&wrong_profile, b"\x89PNG\r\n\x1a\n").expect("image");
		assert_eq!(classify_target(&wrong_profile, false, &settings), TargetKind::File);

		let speedscope = dir.path().join("ss.json");
		std::fs::write(
			&speedscope,
			r#"{"$schema": "https://www.speedscope.app/file-format-schema.json", "shared": {"frames": []}, "profiles": []}"#,
		)
		.expect("speedscope");
		assert_eq!(classify_target(&speedscope, false, &settings), TargetKind::Profile);

		let firefox = dir.path().join("ff.json");
		std::fs::write(
			&firefox,
			r#"{"meta": {"interval": 1, "preprocessedProfileVersion": 48}, "threads": []}"#,
		)
		.expect("firefox");
		assert_eq!(classify_target(&firefox, false, &settings), TargetKind::Profile);

		// Binary garbage named like a text table, notebook, profile, or SQLite
		// project stays `TargetKind::File` (hex) rather than hijacking
		// specialized blocks; Binary Ninja `.bndb` SQLite databases also stay
		// `File` so the disassembler route can claim them.
		for name in ["bad.csv", "bad.ipynb", "bad.cpuprofile", "bad.sqbpro"] {
			let bad = dir.path().join(name);
			std::fs::write(&bad, b"\x00\x01\x02\x03binary").expect("binary garbage");
			assert_eq!(classify_target(&bad, false, &settings), TargetKind::File, "{name}");
		}
		let bndb = dir.path().join("sample.bndb");
		std::fs::write(&bndb, b"SQLite format 3\0rest").expect("bndb");
		assert_eq!(classify_target(&bndb, false, &settings), TargetKind::File);
	}
}
