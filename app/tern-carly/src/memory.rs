//! Carly's workspace: plain Markdown files she reads at the start of every
//! conversation and writes as she learns, as openclaw's agents do.
//!
//! - `SOUL.md`: who Carly is (persona, tone, boundaries); hers to evolve.
//! - `USER.md`: stable facts and preferences about the user; her voice reads it
//!   too, each time it starts.
//! - `MEMORY.md`: durable facts and decisions, curated and short.
//! - `memory/YYYY-MM-DD.md`: the daily notes, running context; today's and
//!   yesterday's load with the rest.
//! - `HEARTBEAT.md`: the checklist the heartbeat follows; one without a task in
//!   it (only headings, comments and blank lines) skips the beat.
//!
//! [`Workspace::ensure`] seeds the missing files from templates; nothing
//! else creates files except Carly's own writes ([`Workspace::write`]).
//! Reads and writes stay inside the workspace: a path that leaves it is an
//! error, never followed.

use std::{
	ffi::OsStr,
	fmt::Write as _,
	fs::{self, File},
	io::{self, Read as _, Write as _},
	path::{Component, Path, PathBuf},
	sync::atomic::{AtomicU64, Ordering},
};

use jiff::{Zoned, civil::Date};

/// Who Carly is.
pub const SOUL: &str = "SOUL.md";
/// What Carly knows about the user.
pub const USER: &str = "USER.md";
/// Durable memory.
pub const MEMORY: &str = "MEMORY.md";
/// The heartbeat's checklist.
pub const HEARTBEAT: &str = "HEARTBEAT.md";
/// The daily notes' folder.
pub const DAILY: &str = "memory";

/// Most characters of one file a conversation starts with; the rest stays on
/// disk for `memory_get`.
pub const FILE_BUDGET: usize = 12_000;

/// Most characters of `USER.md` the realtime voice starts with: its
/// instructions stay short enough that the built-in rules still count.
pub const VOICE_BUDGET: usize = 4_000;

/// Most hits [`Workspace::search`] returns.
pub const MAX_HITS: usize = 40;

/// Maximum bytes read from a single workspace file.
const MAX_READ_BYTES: u64 = 4 * 1024 * 1024;
/// The files [`Workspace::ensure`] seeds, with their templates.
const SEEDS: &[(&str, &str)] = &[
	(SOUL, include_str!("../templates/SOUL.md")),
	(USER, include_str!("../templates/USER.md")),
	(MEMORY, include_str!("../templates/MEMORY.md")),
	(HEARTBEAT, include_str!("../templates/HEARTBEAT.md")),
];

/// A file Carly writes with `memory_write`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
	/// Today's daily note (appended as a timed bullet).
	Daily,
	/// `MEMORY.md`.
	Memory,
	/// `USER.md`.
	User,
	/// `SOUL.md`.
	Soul,
	/// `HEARTBEAT.md`.
	Heartbeat,
}

impl Target {
	/// The target `memory_write` names (`daily`, `MEMORY.md`, `memory`, …).
	pub fn named(name: &str) -> Option<Self> {
		Some(
			match name
				.trim()
				.trim_end_matches(".md")
				.to_ascii_lowercase()
				.as_str()
			{
				"daily" | "today" => Self::Daily,
				"memory" => Self::Memory,
				"user" => Self::User,
				"soul" => Self::Soul,
				"heartbeat" => Self::Heartbeat,
				_ => return None,
			},
		)
	}
}

/// How a write changes its file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
	/// Adds the text at the end.
	Append,
	/// Replaces the whole file.
	Replace,
}

/// One line [`Workspace::search`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
	/// The file, relative to the workspace (`memory/2026-10-03.md`).
	pub path: String,
	/// Its 1-based line.
	pub line: usize,
	/// The line's text, trimmed.
	pub text: String,
}

/// The workspace folder.
#[derive(Clone, Debug)]
pub struct Workspace {
	/// Its root.
	root: PathBuf,
}

impl Workspace {
	/// The workspace at `root` (nothing is read or created yet).
	pub const fn new(root: PathBuf) -> Self {
		Self { root }
	}

	/// Its folder.
	pub fn root(&self) -> &Path {
		&self.root
	}

	/// Creates the folder and seeds every missing file from its template.
	pub fn ensure(&self) -> io::Result<()> {
		fs::create_dir_all(&self.root)?;
		let root = Dir::root(&self.root)?;
		let _ = root.ensure_child(OsStr::new(DAILY))?;
		for (name, template) in SEEDS {
			match root.create_exclusive(OsStr::new(name), template.as_bytes()) {
				Ok(()) => {},
				Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {},
				Err(e) => return Err(e),
			}
		}
		Ok(())
	}

	/// What a conversation starts with: who Carly is, the user, the durable
	/// memory and the daily notes of `today` and the day before, each under
	/// its heading and within [`FILE_BUDGET`]; files that are missing or
	/// empty are left out.
	pub fn bootstrap(&self, today: Date) -> String {
		let mut out = String::new();
		let yesterday = today.yesterday().ok();
		let daily = |date: Option<Date>| date.map(|d| format!("{DAILY}/{d}.md"));
		let files = [
			Some(String::from(SOUL)),
			Some(String::from(USER)),
			Some(String::from(MEMORY)),
			daily(yesterday),
			daily(Some(today)),
		];
		let Ok(root) = Dir::root(&self.root) else {
			return out;
		};
		for name in files.into_iter().flatten() {
			let Ok(text) = read_bounded_from(&root, &name) else {
				continue;
			};
			let text = text.trim();
			if text.is_empty() {
				continue;
			}
			let _ = writeln!(out, "<file path=\"{name}\">");
			out.push_str(clip(text, FILE_BUDGET));
			if text.len() > FILE_BUDGET {
				let _ = write!(
					out,
					"\n[… {} more characters: memory_get \"{name}\" reads the rest]",
					text.len() - clip(text, FILE_BUDGET).len()
				);
			}
			out.push_str("\n</file>\n\n");
		}
		if let Ok(snippets) = root.child(OsStr::new("snippets")) {
			let mut files: Vec<String> = snippets
				.file_names()
				.into_iter()
				.filter(|name| Path::new(name).extension().is_some_and(|ext| ext == "luau"))
				.collect();
			files.sort();
			if !files.is_empty() {
				out.push_str("Saved Lua snippets (available to require; never auto-run):\n");
			}
			for name in files {
				let text = snippets.read_bounded(OsStr::new(&name)).unwrap_or_default();
				let doc = text
					.lines()
					.next()
					.unwrap_or_default()
					.trim()
					.trim_start_matches('-')
					.trim();
				let _ = writeln!(out, "- {}: {}", name, doc.chars().take(200).collect::<String>());
			}
		}
		out.trim_end().to_owned()
	}

	/// The daily note of `date`.
	pub fn daily(&self, date: Date) -> PathBuf {
		self.root.join(DAILY).join(format!("{date}.md"))
	}

	/// Writes `text` to `target`: a daily note gets it as a bullet stamped
	/// with `now`'s time (under a heading of the day when the note is new;
	/// the notes are a log, so `mode` doesn't apply); the other files are
	/// appended to (as a paragraph of its own) or replaced. Returns the file
	/// written, relative to the workspace.
	pub fn write(&self, target: Target, text: &str, mode: Mode, now: &Zoned) -> io::Result<String> {
		let text = text.trim();
		let name = match target {
			Target::Daily => format!("{DAILY}/{}.md", now.date()),
			Target::Memory => String::from(MEMORY),
			Target::User => String::from(USER),
			Target::Soul => String::from(SOUL),
			Target::Heartbeat => String::from(HEARTBEAT),
		};
		let (parent, leaf) = self.open_parent_for_write(&name)?;
		let new = if target != Target::Daily && mode == Mode::Replace {
			format!("{text}\n")
		} else {
			let old = match parent.read_bounded(OsStr::new(&leaf)) {
				Ok(old) => old,
				Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
				Err(e) => return Err(e),
			};
			if target == Target::Daily {
				let mut new = if old.trim().is_empty() {
					format!("# {}\n\n", now.date())
				} else {
					with_newline(old)
				};
				let _ = writeln!(new, "- {} {}", now.strftime("%H:%M"), bullet(text));
				new
			} else {
				let mut new = with_newline(old);
				if !new.is_empty() && !new.ends_with("\n\n") {
					new.push('\n');
				}
				new.push_str(text);
				new.push('\n');
				new
			}
		};
		if new.len() as u64 > MAX_READ_BYTES {
			return Err(io::Error::new(
				io::ErrorKind::InvalidData,
				format!("file exceeds {MAX_READ_BYTES} bytes"),
			));
		}
		parent.write_atomic(OsStr::new(&leaf), new.as_bytes())?;
		Ok(name)
	}

	/// Lines of the workspace's Markdown files holding every word of
	/// `query` (any case), newest daily notes first, at most `limit` (up to
	/// [`MAX_HITS`]).
	pub fn search(&self, query: &str, limit: usize) -> io::Result<Vec<Hit>> {
		let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
		if words.is_empty() {
			return Ok(Vec::new());
		}
		let root = Dir::root(&self.root)?;
		let mut files: Vec<String> = SEEDS.iter().map(|(name, _)| String::from(*name)).collect();
		let mut daily: Vec<String> = match root.child(OsStr::new(DAILY)) {
			Ok(dir) => dir
				.file_names()
				.into_iter()
				.filter(|name| {
					Path::new(name)
						.extension()
						.is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
				})
				.map(|name| format!("{DAILY}/{name}"))
				.collect(),
			Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
			Err(e) => return Err(e),
		};
		daily.sort_unstable_by(|a, b| b.cmp(a));
		files.extend(daily);
		let limit = limit.clamp(1, MAX_HITS);
		let mut hits = Vec::new();
		for name in files {
			let Ok(text) = read_bounded_from(&root, &name) else {
				continue;
			};
			for (index, line) in xutf::lines_str(&text, xutf::LineEnds::Lf).enumerate() {
				let line = line.text();
				let lower = line.to_lowercase();
				if words.iter().all(|w| lower.contains(w.as_str())) {
					hits.push(Hit { path: name.clone(), line: index + 1, text: line.trim().to_owned() });
					if hits.len() == limit {
						return Ok(hits);
					}
				}
			}
		}
		Ok(hits)
	}

	/// Lines `from` (1-based) to `from + lines - 1` of the workspace file
	/// `path`, numbered.
	///
	/// # Errors
	/// A path leaving the workspace, a missing file, or a range past its
	/// end, in words Carly can act on.
	pub fn read(&self, path: &str, from: usize, lines: usize) -> Result<String, String> {
		let from = from.max(1);
		let text = self.read_bounded(path)?;
		let total = xutf::lines_str(&text, xutf::LineEnds::Lf).count();
		if total == 0 {
			return Ok(format!("{path} is empty"));
		}
		if from > total {
			return Err(format!("{path} has {total} lines"));
		}
		let mut out = String::new();
		for (index, line) in xutf::lines_str(&text, xutf::LineEnds::Lf)
			.enumerate()
			.skip(from - 1)
			.take(lines.max(1))
		{
			let _ = writeln!(out, "{:>4}  {}", index + 1, line.text());
		}
		let shown = from - 1 + lines.max(1);
		if shown < total {
			let _ = write!(out, "[… {} more lines]", total - shown);
		}
		Ok(out.trim_end().to_owned())
	}

	/// The heartbeat's checklist, absent when `HEARTBEAT.md` is missing or
	/// contains only headings, HTML comments and blank lines.
	///
	/// # Errors
	/// The file exists but cannot be read as UTF-8.
	pub fn checklist(&self) -> io::Result<Option<String>> {
		let root = match Dir::root(&self.root) {
			Ok(root) => root,
			Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
			Err(error) => return Err(error),
		};
		match root.read_bounded(OsStr::new(HEARTBEAT)) {
			Ok(text) => Ok(has_content(&text).then(|| text.trim().to_owned())),
			Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
			Err(error) => Err(error),
		}
	}

	/// What the realtime voice is told about the user: the first
	/// [`VOICE_BUDGET`] characters of `USER.md`, `None` while it holds only
	/// headings, HTML comments and blank lines.
	pub fn preferences(&self) -> Option<String> {
		let text = self.read_bounded(USER).ok()?;
		if !has_content(&text) {
			return None;
		}
		let text = text.trim();
		let end = text
			.char_indices()
			.nth(VOICE_BUDGET)
			.map_or(text.len(), |(end, _)| end);
		Some(text[..end].to_owned())
	}

	/// Reads `path` (relative, `/`-separated) inside the workspace through
	/// dir-handle-relative no-follow opens, rejecting symlinks and oversized
	/// files.
	fn read_bounded(&self, path: &str) -> Result<String, String> {
		let outside = || format!("{path} is not a file in Carly's workspace");
		let parts = split_relative(path).ok_or_else(outside)?;
		let root = Dir::root(&self.root).map_err(|e| format!("cannot read {path}: {e}"))?;
		let mut dir = root;
		for part in &parts[..parts.len() - 1] {
			dir = match dir.child(OsStr::new(part)) {
				Ok(next) => next,
				Err(e) if is_symlink_loop(&e) => return Err(outside()),
				Err(e) => return Err(format!("cannot read {path}: {e}")),
			};
		}
		let leaf = &parts[parts.len() - 1];
		match dir.read_bounded(OsStr::new(leaf)) {
			Ok(text) => Ok(text),
			Err(e) if is_symlink_loop(&e) => Err(outside()),
			Err(e) => Err(format!("cannot read {path}: {e}")),
		}
	}

	/// Opens (creating missing directories without following symlinks) the
	/// parent directory handle and returns `(parent, leaf_name)` for `name`.
	fn open_parent_for_write(&self, name: &str) -> io::Result<(Dir, String)> {
		let parts = split_relative(name).ok_or_else(|| {
			io::Error::new(
				io::ErrorKind::PermissionDenied,
				format!("{name} is not a file in Carly's workspace"),
			)
		})?;
		fs::create_dir_all(&self.root)?;
		let mut dir = Dir::root(&self.root)?;
		for part in &parts[..parts.len() - 1] {
			dir = dir.ensure_child(OsStr::new(part))?;
		}
		let leaf = parts[parts.len() - 1].clone();
		if dir.is_symlink(OsStr::new(&leaf)) {
			return Err(io::Error::new(
				io::ErrorKind::PermissionDenied,
				format!("{name} is a symlink outside Carly's workspace"),
			));
		}
		Ok((dir, leaf))
	}
}

/// Splits a workspace-relative path into normal UTF-8 components, rejecting
/// absolute paths, parent traversals (`..`), and empty paths.
fn split_relative(path: &str) -> Option<Vec<String>> {
	let mut parts = Vec::new();
	for c in Path::new(path.trim()).components() {
		match c {
			Component::Normal(part) => parts.push(part.to_str()?.to_owned()),
			Component::CurDir => {},
			_ => return None,
		}
	}
	(!parts.is_empty()).then_some(parts)
}

/// Reads a relative path under an already-opened workspace `root` handle.
fn read_bounded_from(root: &Dir, path: &str) -> io::Result<String> {
	let parts = split_relative(path)
		.ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "invalid path"))?;
	let mut dir = root.try_clone()?;
	for part in &parts[..parts.len() - 1] {
		dir = dir.child(OsStr::new(part))?;
	}
	dir.read_bounded(OsStr::new(&parts[parts.len() - 1]))
}

fn is_symlink_loop(err: &io::Error) -> bool {
	#[cfg(unix)]
	{
		err.raw_os_error() == Some(libc::ELOOP)
	}
	#[cfg(not(unix))]
	{
		let _ = err;
		false
	}
}

/// Reads a regular file handle up to [`MAX_READ_BYTES`] bytes as UTF-8.
fn read_bounded_handle(file: File) -> io::Result<String> {
	if !file.metadata()?.is_file() {
		return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
	}
	let mut buf = Vec::new();
	file.take(MAX_READ_BYTES + 1).read_to_end(&mut buf)?;
	if buf.len() as u64 > MAX_READ_BYTES {
		return Err(io::Error::new(
			io::ErrorKind::InvalidData,
			format!("file exceeds {MAX_READ_BYTES} bytes"),
		));
	}
	String::from_utf8(buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn temp_name() -> String {
	static SEQ: AtomicU64 = AtomicU64::new(0);
	let seq = SEQ.fetch_add(1, Ordering::Relaxed);
	let nanos = std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.unwrap_or_default()
		.as_nanos();
	format!(".tmp-{}-{nanos}-{seq}", std::process::id())
}

#[cfg(unix)]
struct Dir(std::os::fd::OwnedFd);

#[cfg(unix)]
impl Dir {
	fn cstr(name: &OsStr) -> io::Result<std::ffi::CString> {
		use std::os::unix::ffi::OsStrExt as _;
		std::ffi::CString::new(name.as_bytes())
			.map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))
	}

	fn from_raw(fd: libc::c_int) -> io::Result<Self> {
		use std::os::fd::FromRawFd as _;
		if fd < 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: `fd` is a newly opened, valid file descriptor.
		Ok(Self(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) }))
	}

	fn root(path: &Path) -> io::Result<Self> {
		let path = Self::cstr(path.as_os_str())?;
		// SAFETY: valid C string and flags.
		Self::from_raw(unsafe {
			libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC)
		})
	}

	fn try_clone(&self) -> io::Result<Self> {
		Ok(Self(self.0.try_clone()?))
	}

	fn child(&self, name: &OsStr) -> io::Result<Self> {
		use std::os::fd::AsRawFd as _;
		let name = Self::cstr(name)?;
		// SAFETY: valid directory fd, C string, and flags.
		Self::from_raw(unsafe {
			libc::openat(
				self.0.as_raw_fd(),
				name.as_ptr(),
				libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
			)
		})
	}

	fn ensure_child(&self, name: &OsStr) -> io::Result<Self> {
		use std::os::fd::AsRawFd as _;
		let cname = Self::cstr(name)?;
		// SAFETY: valid directory fd, C string, and mode.
		let rc = unsafe { libc::mkdirat(self.0.as_raw_fd(), cname.as_ptr(), 0o700) };
		if rc < 0 {
			let err = io::Error::last_os_error();
			if err.kind() != io::ErrorKind::AlreadyExists {
				return Err(err);
			}
		}
		self.child(name)
	}

	fn is_symlink(&self, name: &OsStr) -> bool {
		use std::os::fd::AsRawFd as _;
		let Ok(cname) = Self::cstr(name) else {
			return false;
		};
		// SAFETY: `st` is initialized by `fstatat` before reading.
		let mut st: libc::stat = unsafe { std::mem::zeroed() };
		// SAFETY: valid directory fd, C string, out pointer, and flag.
		let rc = unsafe {
			libc::fstatat(self.0.as_raw_fd(), cname.as_ptr(), &raw mut st, libc::AT_SYMLINK_NOFOLLOW)
		};
		rc == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFLNK
	}

	fn read_bounded(&self, name: &OsStr) -> io::Result<String> {
		use std::os::fd::{AsRawFd as _, FromRawFd as _};
		let name = Self::cstr(name)?;
		// SAFETY: valid directory fd, C string, and flags. `O_NONBLOCK` avoids
		// blocking on FIFOs.
		let fd = unsafe {
			libc::openat(
				self.0.as_raw_fd(),
				name.as_ptr(),
				libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
			)
		};
		if fd < 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: `fd` is a newly opened, valid file descriptor.
		let file = unsafe { File::from_raw_fd(fd) };
		read_bounded_handle(file)
	}

	fn file_names(&self) -> Vec<String> {
		use std::os::fd::AsRawFd as _;
		let Ok(dup) = self.0.try_clone() else {
			return Vec::new();
		};
		// SAFETY: `fdopendir` takes ownership of `dup` on success.
		let dirp = unsafe { libc::fdopendir(dup.as_raw_fd()) };
		if dirp.is_null() {
			return Vec::new();
		}
		std::mem::forget(dup);
		let mut names = Vec::new();
		loop {
			// SAFETY: `dirp` is a valid open `DIR*`.
			let entry = unsafe { libc::readdir(dirp) };
			if entry.is_null() {
				break;
			}
			// SAFETY: `d_name` is a NUL-terminated C string inside `entry`.
			let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
			if let Ok(s) = name.to_str()
				&& s != "."
				&& s != ".."
			{
				names.push(s.to_owned());
			}
		}
		// SAFETY: `dirp` is closed once here.
		unsafe {
			libc::closedir(dirp);
		}
		names
	}

	fn create_exclusive(&self, name: &OsStr, bytes: &[u8]) -> io::Result<()> {
		use std::os::fd::{AsRawFd as _, FromRawFd as _};
		let cname = Self::cstr(name)?;
		// SAFETY: valid directory fd, C string, flags, and mode.
		let fd = unsafe {
			libc::openat(
				self.0.as_raw_fd(),
				cname.as_ptr(),
				libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
				0o600 as libc::c_uint,
			)
		};
		if fd < 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: `fd` is a newly opened, valid file descriptor.
		let mut file = unsafe { File::from_raw_fd(fd) };
		file.write_all(bytes)
	}

	fn write_atomic(&self, name: &OsStr, bytes: &[u8]) -> io::Result<()> {
		use std::os::fd::{AsRawFd as _, FromRawFd as _};
		let target = Self::cstr(name)?;
		let mut created = None;
		for _ in 0..16 {
			let tmp_s = temp_name();
			let tmp_c = Self::cstr(OsStr::new(&tmp_s))?;
			// SAFETY: valid directory fd, C string, flags, and mode.
			let fd = unsafe {
				libc::openat(
					self.0.as_raw_fd(),
					tmp_c.as_ptr(),
					libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
					0o600 as libc::c_uint,
				)
			};
			if fd >= 0 {
				// SAFETY: `fd` is a newly opened, valid file descriptor.
				created = Some((tmp_c, unsafe { File::from_raw_fd(fd) }));
				break;
			}
			let err = io::Error::last_os_error();
			if err.kind() != io::ErrorKind::AlreadyExists {
				return Err(err);
			}
		}
		let (tmp_c, mut file) =
			created.ok_or_else(|| io::Error::from(io::ErrorKind::AlreadyExists))?;
		let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
		drop(file);
		if let Err(err) = write_res {
			// SAFETY: valid directory fd and temp file name.
			unsafe {
				libc::unlinkat(self.0.as_raw_fd(), tmp_c.as_ptr(), 0);
			}
			return Err(err);
		}
		if self.is_symlink(name) {
			// SAFETY: valid directory fd and temp file name.
			unsafe {
				libc::unlinkat(self.0.as_raw_fd(), tmp_c.as_ptr(), 0);
			}
			return Err(io::Error::new(io::ErrorKind::PermissionDenied, "target is a symlink"));
		}
		// SAFETY: valid directory fd and C strings.
		let rc = unsafe {
			libc::renameat(self.0.as_raw_fd(), tmp_c.as_ptr(), self.0.as_raw_fd(), target.as_ptr())
		};
		if rc < 0 {
			let err = io::Error::last_os_error();
			// SAFETY: valid directory fd and temp file name.
			unsafe {
				libc::unlinkat(self.0.as_raw_fd(), tmp_c.as_ptr(), 0);
			}
			return Err(err);
		}
		Ok(())
	}
}

#[cfg(not(unix))]
struct Dir(PathBuf);

#[cfg(not(unix))]
impl Dir {
	fn root(path: &Path) -> io::Result<Self> {
		Ok(Self(path.to_owned()))
	}

	fn try_clone(&self) -> io::Result<Self> {
		Ok(Self(self.0.clone()))
	}

	fn child(&self, name: &OsStr) -> io::Result<Self> {
		let path = self.0.join(name);
		let meta = fs::symlink_metadata(&path)?;
		if meta.file_type().is_symlink() || !meta.is_dir() {
			return Err(io::Error::new(io::ErrorKind::PermissionDenied, "not a regular directory"));
		}
		Ok(Self(path))
	}

	fn ensure_child(&self, name: &OsStr) -> io::Result<Self> {
		let path = self.0.join(name);
		match fs::create_dir(&path) {
			Ok(()) => {},
			Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {},
			Err(e) => return Err(e),
		}
		self.child(name)
	}

	fn is_symlink(&self, name: &OsStr) -> bool {
		fs::symlink_metadata(self.0.join(name)).is_ok_and(|m| m.file_type().is_symlink())
	}

	fn read_bounded(&self, name: &OsStr) -> io::Result<String> {
		let path = self.0.join(name);
		let meta = fs::symlink_metadata(&path)?;
		if meta.file_type().is_symlink() || !meta.is_file() {
			return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
		}
		read_bounded_handle(File::open(path)?)
	}

	fn file_names(&self) -> Vec<String> {
		let Ok(entries) = fs::read_dir(&self.0) else {
			return Vec::new();
		};
		entries
			.filter_map(Result::ok)
			.filter_map(|e| e.file_name().into_string().ok())
			.collect()
	}

	fn create_exclusive(&self, name: &OsStr, bytes: &[u8]) -> io::Result<()> {
		let mut file = fs::OpenOptions::new()
			.write(true)
			.create_new(true)
			.open(self.0.join(name))?;
		file.write_all(bytes)
	}

	fn write_atomic(&self, name: &OsStr, bytes: &[u8]) -> io::Result<()> {
		let target = self.0.join(name);
		let tmp = self.0.join(temp_name());
		let mut file = fs::OpenOptions::new()
			.write(true)
			.create_new(true)
			.open(&tmp)?;
		let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
		drop(file);
		if let Err(err) = write_res {
			let _ = fs::remove_file(&tmp);
			return Err(err);
		}
		if self.is_symlink(name) {
			let _ = fs::remove_file(&tmp);
			return Err(io::Error::new(io::ErrorKind::PermissionDenied, "target is a symlink"));
		}
		fs::rename(&tmp, target)
	}
}

/// Whether a workspace file says anything: a line that is not blank, a
/// heading or inside an HTML comment.
fn has_content(text: &str) -> bool {
	let mut comment = false;
	for line in xutf::lines_str(text, xutf::LineEnds::Lf) {
		let mut rest = line.text().trim();
		loop {
			if comment {
				match rest.find("-->") {
					Some(end) => {
						comment = false;
						rest = rest[end + 3..].trim();
					},
					None => break,
				}
			} else if let Some(start) = rest.find("<!--") {
				if !rest[..start].trim().is_empty() {
					return true;
				}
				comment = true;
				rest = &rest[start + 4..];
			} else {
				if !rest.is_empty() && !rest.starts_with('#') {
					return true;
				}
				break;
			}
		}
	}
	false
}

/// `text` as one bullet's body: its lines joined, so a note stays one item.
fn bullet(text: &str) -> String {
	xutf::lines_str(text, xutf::LineEnds::Lf)
		.map(|line| line.text().trim())
		.filter(|l| !l.is_empty())
		.collect::<Vec<_>>()
		.join(" ")
}

/// `text` ending in a newline unless empty.
fn with_newline(mut text: String) -> String {
	if !text.is_empty() && !text.ends_with('\n') {
		text.push('\n');
	}
	text
}

/// The first `max` bytes of `text`, cut at a character boundary.
fn clip(text: &str, max: usize) -> &str {
	if text.len() <= max {
		return text;
	}
	&text[..text.floor_char_boundary(max)]
}

#[cfg(test)]
mod tests {
	use jiff::civil::date;

	use super::*;

	fn at(time: &str) -> Zoned {
		format!("{time}[UTC]").parse().expect("a zoned time")
	}

	fn workspace() -> (tempfile::TempDir, Workspace) {
		let dir = tempfile::tempdir().expect("a temporary directory");
		let ws = Workspace::new(dir.path().join("carly"));
		ws.ensure().expect("the workspace seeds");
		(dir, ws)
	}

	#[test]
	fn ensure_seeds_missing_files_and_keeps_edited_ones() {
		let (_dir, ws) = workspace();
		fs::write(ws.root().join(USER), "Prefers terse answers.\n").unwrap();
		fs::remove_file(ws.root().join(MEMORY)).unwrap();
		ws.ensure().unwrap();
		assert_eq!(fs::read_to_string(ws.root().join(USER)).unwrap(), "Prefers terse answers.\n");
		assert!(ws.root().join(MEMORY).is_file());
	}

	#[test]
	fn bootstrap_lists_snippet_docs_without_their_code() {
		let (_dir, ws) = workspace();
		let snippets = ws.root().join("snippets");
		fs::create_dir_all(&snippets).unwrap();
		fs::write(snippets.join("z.luau"), "-- Last snippet\nerror('never execute me')").unwrap();
		fs::write(snippets.join("a.luau"), "--- First snippet\nreturn 42").unwrap();
		let text = ws.bootstrap(date(2026, 10, 3));
		assert!(text.contains("- a.luau: First snippet"));
		assert!(text.contains("- z.luau: Last snippet"));
		assert!(text.find("a.luau").unwrap() < text.find("z.luau").unwrap());
		assert!(!text.contains("never execute me"));
		assert!(!text.contains("return 42"));
	}

	#[test]
	fn a_fresh_checklist_has_no_tasks_and_an_edited_one_does() {
		let (_dir, ws) = workspace();
		assert_eq!(ws.checklist().unwrap(), None);
		assert!(!has_content("# Heartbeat\n\n<!-- one\n- [ ] in a comment\n-->\n## Later\n"));
		assert!(has_content("# Heartbeat\n<!-- note --> - check the build pane\n"));
		assert!(has_content("- Tell me when the build in the `cargo` pane finishes\n"));
	}

	#[test]
	fn the_voice_gets_written_preferences_up_to_its_budget() {
		let (_dir, ws) = workspace();
		let file = ws.root().join(USER);
		assert_eq!(ws.preferences(), None, "the seeded file is only a note");
		let full = "é".repeat(VOICE_BUDGET);
		fs::write(&file, format!("{full}\n")).unwrap();
		assert_eq!(ws.preferences().unwrap(), full);
		fs::write(&file, format!("{full}é")).unwrap();
		assert_eq!(ws.preferences().unwrap(), full);
		fs::remove_file(&file).unwrap();
		assert_eq!(ws.preferences(), None);
	}

	#[test]
	fn daily_notes_start_with_the_date_and_take_stamped_bullets() {
		let (_dir, ws) = workspace();
		let now = at("2026-10-03T09:05:00");
		ws.write(Target::Daily, "Asked to watch\nthe release build", Mode::Append, &now)
			.unwrap();
		ws.write(Target::Daily, "Build passed", Mode::Replace, &at("2026-10-03T09:40:00"))
			.unwrap();
		assert_eq!(
			fs::read_to_string(ws.daily(date(2026, 10, 3))).unwrap(),
			"# 2026-10-03\n\n- 09:05 Asked to watch the release build\n- 09:40 Build passed\n"
		);
	}

	#[test]
	fn memory_appends_as_paragraphs_and_replaces_whole() {
		let (_dir, ws) = workspace();
		let now = at("2026-10-03T09:00:00");
		ws.write(Target::Memory, "Main repo: ~/work/stencil", Mode::Replace, &now)
			.unwrap();
		ws.write(Target::Memory, "Deploys go through publish.py", Mode::Append, &now)
			.unwrap();
		assert_eq!(
			fs::read_to_string(ws.root().join(MEMORY)).unwrap(),
			"Main repo: ~/work/stencil\n\nDeploys go through publish.py\n"
		);
	}

	#[test]
	fn bootstrap_loads_the_two_latest_days_and_clips_long_files() {
		let (_dir, ws) = workspace();
		let today = date(2026, 10, 3);
		fs::write(ws.daily(date(2026, 10, 1)), "too old").unwrap();
		fs::write(ws.daily(date(2026, 10, 2)), "yesterday's note").unwrap();
		fs::write(ws.daily(today), "today's note").unwrap();
		fs::write(ws.root().join(MEMORY), "x".repeat(FILE_BUDGET + 10)).unwrap();
		let boot = ws.bootstrap(today);
		assert!(boot.contains("<file path=\"memory/2026-10-02.md\">\nyesterday's note\n</file>"));
		assert!(boot.contains("today's note"));
		assert!(!boot.contains("too old"));
		assert!(boot.contains("[… 10 more characters: memory_get \"MEMORY.md\" reads the rest]"));
	}

	#[test]
	fn search_matches_every_word_newest_day_first() {
		let (_dir, ws) = workspace();
		fs::write(ws.daily(date(2026, 10, 2)), "- Deploy staging FAILED").unwrap();
		fs::write(ws.daily(date(2026, 10, 3)), "- deploy staging ok\n- deploy prod").unwrap();
		let hits = ws.search("Deploy staging", 10).unwrap();
		let found: Vec<(&str, usize)> = hits.iter().map(|h| (h.path.as_str(), h.line)).collect();
		assert_eq!(found, [("memory/2026-10-03.md", 1), ("memory/2026-10-02.md", 1)]);
		assert!(ws.search("  ", 10).unwrap().is_empty());
	}

	#[test]
	fn read_numbers_lines_and_refuses_paths_outside() {
		let (_dir, ws) = workspace();
		fs::write(ws.root().join(MEMORY), "one\ntwo\nthree\n").unwrap();
		assert_eq!(ws.read("MEMORY.md", 0, 1).unwrap(), ws.read("MEMORY.md", 1, 1).unwrap());
		assert_eq!(ws.read("MEMORY.md", 2, 1).unwrap(), "   2  two\n[… 1 more lines]");
		assert_eq!(ws.read("MEMORY.md", 9, 1).unwrap_err(), "MEMORY.md has 3 lines");
		for escape in ["../settings.json", "/etc/passwd", ""] {
			assert!(ws.read(escape, 1, 5).is_err(), "{escape} must stay outside");
		}
	}

	#[cfg(unix)]
	#[test]
	fn read_and_write_reject_symlink_escapes_and_oversized_files() {
		let (dir, ws) = workspace();
		let outside_dir = dir.path().join("outside");
		fs::create_dir_all(&outside_dir).unwrap();
		let secret = outside_dir.join("secret.txt");
		fs::write(&secret, "secret-outside-carly-workspace\n").unwrap();

		// File symlink inside workspace pointing outside
		std::os::unix::fs::symlink(&secret, ws.root().join("note.md")).unwrap();
		assert!(ws.read("note.md", 1, 10).is_err());

		// Directory symlink inside workspace pointing outside
		std::os::unix::fs::symlink(&outside_dir, ws.root().join("linked")).unwrap();
		assert!(ws.read("linked/secret.txt", 1, 10).is_err());

		// Write target replaced by symlink pointing outside
		fs::remove_file(ws.root().join(MEMORY)).unwrap();
		std::os::unix::fs::symlink(&secret, ws.root().join(MEMORY)).unwrap();
		assert!(
			ws.write(Target::Memory, "overwrite", Mode::Replace, &at("2026-10-03T09:00:00"))
				.is_err()
		);
		assert_eq!(fs::read_to_string(&secret).unwrap(), "secret-outside-carly-workspace\n");

		// Daily directory replaced by symlink pointing outside
		let daily_dir = ws.root().join(DAILY);
		let _ = fs::remove_dir_all(&daily_dir);
		std::os::unix::fs::symlink(&outside_dir, &daily_dir).unwrap();
		assert!(
			ws.write(Target::Daily, "escape", Mode::Append, &at("2026-10-03T09:00:00"))
				.is_err()
		);
		assert!(!outside_dir.join("2026-10-03.md").exists());

		// Oversized file is rejected by read/search/checklist/preferences,
		// cannot be appended past the limit, and can be recovered via Replace.
		fs::remove_file(ws.root().join(MEMORY)).unwrap();
		let exact = "a".repeat(MAX_READ_BYTES as usize - 1);
		assert!(
			ws.write(Target::Memory, &exact, Mode::Replace, &at("2026-10-03T09:00:00"))
				.is_ok()
		);
		assert!(ws.read("MEMORY.md", 1, 1).is_ok());
		assert!(
			ws.write(Target::Memory, "x", Mode::Append, &at("2026-10-03T09:00:00"))
				.is_err()
		);

		let big = ws.root().join(MEMORY);
		fs::write(&big, vec![b'a'; (MAX_READ_BYTES as usize) + 1]).unwrap();
		assert!(ws.read("MEMORY.md", 1, 10).is_err());
		assert!(
			ws.write(Target::Memory, "recovered", Mode::Replace, &at("2026-10-03T09:00:00"))
				.is_ok()
		);
		assert_eq!(ws.read("MEMORY.md", 1, 10).unwrap(), "   1  recovered");
	}

	#[cfg(unix)]
	#[test]
	fn ensure_and_other_readers_enforce_workspace_boundary() {
		let (dir, ws) = workspace();
		let outside_dir = dir.path().join("outside");
		fs::create_dir_all(&outside_dir).unwrap();
		let missing = outside_dir.join("missing.md");
		fs::remove_file(ws.root().join(SOUL)).unwrap();
		std::os::unix::fs::symlink(&missing, ws.root().join(SOUL)).unwrap();
		assert!(ws.ensure().is_ok());
		assert!(!missing.exists(), "ensure must not create through dangling symlink");

		let secret = outside_dir.join("secret.md");
		fs::write(&secret, "top-secret-token\n").unwrap();
		fs::remove_file(ws.root().join(HEARTBEAT)).unwrap();
		std::os::unix::fs::symlink(&secret, ws.root().join(HEARTBEAT)).unwrap();
		assert!(ws.checklist().is_err());
		assert!(ws.search("top-secret-token", 10).unwrap().is_empty());
		fs::remove_file(ws.root().join(USER)).unwrap();
		std::os::unix::fs::symlink(&secret, ws.root().join(USER)).unwrap();
		assert!(ws.preferences().is_none());
		assert!(!ws.bootstrap(date(2026, 10, 3)).contains("top-secret-token"));
	}
}
