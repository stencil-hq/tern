//! File watches for `tern.fs.watch` and the changes waiting for
//! `file_changed`.

#[cfg(test)]
pub use imp::park;
pub use imp::{FileWatches, changed_files, next_changed_file, stop};
pub(super) use imp::{unwatch, watch};

use crate::vm::State;

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod imp {
	use std::{
		collections::{HashMap, VecDeque},
		fs, io,
		path::{Path, PathBuf},
		rc::Rc,
		sync::Arc,
		time::Duration,
	};

	use flume::{Receiver, Sender};
	use mlua::{AnyUserData, Lua};
	use parking_lot::Mutex;
	use stencil_i18n::{Locale, active_locale, tr, with_locale};
	use stencil_os::watch::{Event, FileWatch};
	use stencil_thread::{Builder, Qos, Wake};

	use super::State;
	use crate::api::{
		Outcome, Results,
		awaitable::{self, Awaitable},
		fs::io_error,
	};

	/// Most files one VM may watch.
	const MAX_FILE_WATCHES: usize = 64;
	/// How long changes are collected before the sink hears of them.
	const WATCH_LATENCY: Duration = Duration::from_millis(100);
	/// How many symlinks one watched path may follow.
	const MAX_SYMLINK_HOPS: usize = 40;

	/// A watched path and the file its final symlink points at, when it is a
	/// symlink.
	struct Watched {
		id:      u64,
		path:    PathBuf,
		target:  Option<PathBuf>,
		active:  bool,
		waiters: Vec<Results>,
	}

	/// Watched files and the changes waiting for the VM's owner.
	struct Paths {
		watched: Vec<Watched>,
		changed: VecDeque<PathBuf>,
	}

	/// What the Lua thread asks the VM's watch worker to do.
	enum Command {
		Watch {
			id:     u64,
			path:   PathBuf,
			locale: Locale,
		},
		Unwatch {
			id: u64,
		},
		#[cfg(test)]
		Park {
			entered: Sender<()>,
			release: Receiver<()>,
		},
	}

	/// One VM's file watches and the commands its worker runs.
	pub struct FileWatches {
		paths:    Arc<Mutex<Paths>>,
		commands: Sender<Command>,
	}

	impl FileWatches {
		fn start(wake: Wake) -> io::Result<Self> {
			let paths = Arc::new(Mutex::new(Paths { watched: Vec::new(), changed: VecDeque::new() }));
			let (commands, rx) = flume::unbounded();
			let worker_paths = Arc::clone(&paths);
			Builder::new("tern-plugin-file-watch", Qos::User)
				.spawn(move || run(worker_paths, wake, rx))
				.map(drop)?;
			Ok(Self { paths, commands })
		}
	}

	impl Drop for FileWatches {
		fn drop(&mut self) {
			let mut paths = self.paths.lock();
			paths.watched.clear();
			paths.changed.clear();
		}
	}

	fn raise(path: &Path, error: io::Error) -> mlua::Error {
		mlua::Error::runtime(io_error("watch", path, error))
	}

	fn limit_error() -> io::Error {
		io::Error::new(
			io::ErrorKind::InvalidInput,
			tr!("fs.watch_limit", limit = MAX_FILE_WATCHES.to_string()),
		)
	}

	/// Follows a final symlink, also to a missing target. Relative links join
	/// the link's folder; paths stay absolute without canonicalizing.
	fn symlink_target(path: &Path) -> Option<PathBuf> {
		let mut current = path.to_path_buf();
		let mut target = None;
		for _ in 0..MAX_SYMLINK_HOPS {
			let Ok(meta) = fs::symlink_metadata(&current) else {
				break;
			};
			if !meta.file_type().is_symlink() {
				break;
			}
			let Ok(link) = fs::read_link(&current) else {
				break;
			};
			let next = if link.is_absolute() {
				link
			} else {
				current
					.parent()
					.map_or_else(|| link.clone(), |parent| parent.join(&link))
			};
			let next = std::path::absolute(&next).unwrap_or(next);
			target = Some(next.clone());
			current = next;
		}
		target
	}

	/// The worker: owns the backend watch and answers commands in order.
	fn run(paths: Arc<Mutex<Paths>>, wake: Wake, commands: Receiver<Command>) {
		let mut watch: Option<FileWatch> = None;
		let mut held: HashMap<u64, (PathBuf, Option<PathBuf>)> = HashMap::new();
		while let Ok(command) = commands.recv() {
			match command {
				Command::Watch { id, path, locale } => {
					if !paths.lock().watched.iter().any(|entry| entry.id == id) {
						continue;
					}
					let result = with_locale(locale, || {
						watch_file(&paths, &wake, &mut watch, &mut held, id, &path)
					});
					match result {
						Ok(target) => {
							let waiters = {
								let mut guard = paths.lock();
								match guard.watched.iter_mut().find(|entry| entry.id == id) {
									Some(entry) => {
										entry.target = target;
										entry.active = true;
										std::mem::take(&mut entry.waiters)
									},
									None => Vec::new(),
								}
							};
							for waiter in waiters {
								waiter.push(Outcome::Bytes(Ok(None)));
							}
						},
						Err(error) => {
							let waiters = {
								let mut guard = paths.lock();
								match guard.watched.iter().position(|entry| entry.id == id) {
									Some(index) => guard.watched.remove(index).waiters,
									None => Vec::new(),
								}
							};
							for waiter in waiters {
								waiter.push(Outcome::Bytes(Err(error.clone())));
							}
						},
					}
				},
				Command::Unwatch { id } => {
					if let Some((path, target)) = held.remove(&id)
						&& let Some(watch) = watch.as_ref()
					{
						let used = |path: &Path| {
							held.values().any(|(held_path, held_target)| {
								held_path == path || held_target.as_deref() == Some(path)
							})
						};
						if !used(&path) {
							watch.remove(&path);
						}
						if let Some(target) = target
							&& !used(&target)
						{
							watch.remove(&target);
						}
					}
				},
				#[cfg(test)]
				Command::Park { entered, release } => {
					let _ = entered.send(());
					let _ = release.recv();
				},
			}
		}
	}

	/// Watches `path` off the VM's thread: stat, follow a final symlink, start
	/// the backend if needed, register, mark held and flush before returning.
	fn watch_file(
		paths: &Arc<Mutex<Paths>>,
		wake: &Wake,
		watch: &mut Option<FileWatch>,
		held: &mut HashMap<u64, (PathBuf, Option<PathBuf>)>,
		id: u64,
		path: &Path,
	) -> Result<Option<PathBuf>, String> {
		match fs::metadata(path) {
			Ok(meta) if !meta.is_file() => {
				return Err(io_error(
					"watch",
					path,
					io::Error::new(io::ErrorKind::InvalidInput, tr!("fs.not_file")),
				));
			},
			Ok(_) => {},
			Err(error) if error.kind() == io::ErrorKind::NotFound => {},
			Err(error) => return Err(io_error("watch", path, error)),
		}
		let target = symlink_target(path);
		let file_watch = if let Some(watch) = watch.as_mut() {
			watch
		} else {
			let sink_paths = Arc::clone(paths);
			let sink_wake = wake.clone();
			let sink = move |events: Vec<Event>| {
				let mut pushed = false;
				{
					let mut guard = sink_paths.lock();
					let Paths { watched, changed } = &mut *guard;
					for event in events {
						let path = match event {
							Event::File(path) | Event::Removed(path) => path,
							Event::Dir(_) | Event::Rescan(_) => continue,
						};
						for entry in watched.iter() {
							if entry.active
								&& (entry.path == path || entry.target.as_deref() == Some(path.as_path()))
								&& !changed.contains(&entry.path)
							{
								changed.push_back(entry.path.clone());
								pushed = true;
							}
						}
					}
				}
				if pushed {
					sink_wake.wake();
				}
			};
			let started = stencil_os::watch::regular_files(WATCH_LATENCY, sink)
				.map_err(|error| io_error("watch", path, error))?;
			watch.insert(started)
		};
		file_watch.add(path);
		if let Some(target) = &target {
			file_watch.add(target);
		}
		held.insert(id, (path.to_path_buf(), target.clone()));
		file_watch.flush();
		Ok(target)
	}

	/// Starts watching `path`, returning an awaitable that settles once the
	/// worker has watched it or failed.
	///
	/// # Errors
	/// When the path is already at the watch limit or the worker cannot start.
	pub fn watch(lua: &Lua, state: &Rc<State>, raw: &str) -> mlua::Result<AnyUserData> {
		let resolved = state.resolve(raw);
		let path = std::path::absolute(&resolved).unwrap_or(resolved);
		let locale = active_locale();
		let (paths, commands) = {
			let mut slot = state.file_watches.borrow_mut();
			let watches = if let Some(watches) = slot.as_ref() {
				watches
			} else {
				let started = FileWatches::start(state.wake.clone()).map_err(|e| raise(&path, e))?;
				slot.insert(started)
			};
			(Arc::clone(&watches.paths), watches.commands.clone())
		};
		let value = awaitable::hold(lua, state, "fs.watch")?;
		let id = value.borrow::<Awaitable>()?.id;
		let waiter = Results { id, finished: Arc::clone(&state.finished), wake: state.wake.clone() };
		enum Next {
			Settle(Results),
			Watch,
		}
		let next = {
			let mut guard = paths.lock();
			match guard.watched.iter_mut().find(|entry| entry.path == path) {
				Some(entry) if !entry.active => {
					entry.waiters.push(waiter);
					return Ok(value);
				},
				Some(_) => Next::Settle(waiter),
				None => {
					if guard.watched.len() >= MAX_FILE_WATCHES {
						return Err(raise(&path, limit_error()));
					}
					guard.watched.push(Watched {
						id,
						path: path.clone(),
						target: None,
						active: false,
						waiters: vec![waiter],
					});
					Next::Watch
				},
			}
		};
		match next {
			Next::Settle(waiter) => waiter.push(Outcome::Bytes(Ok(None))),
			Next::Watch => {
				let _ = commands.send(Command::Watch { id, path, locale });
			},
		}
		Ok(value)
	}

	/// Stops watching `path`; not watching it is a no-op.
	pub fn unwatch(state: &State, raw: &str) {
		let resolved = state.resolve(raw);
		let path = std::path::absolute(&resolved).unwrap_or(resolved);
		let slot = state.file_watches.borrow();
		let Some(watches) = slot.as_ref() else {
			return;
		};
		let entry = {
			let mut guard = watches.paths.lock();
			let Some(index) = guard.watched.iter().position(|entry| entry.path == path) else {
				return;
			};
			let entry = guard.watched.remove(index);
			guard.changed.retain(|queued| *queued != entry.path);
			entry
		};
		let id = entry.id;
		for waiter in entry.waiters {
			waiter.push(Outcome::Bytes(Ok(None)));
		}
		let _ = watches.commands.send(Command::Unwatch { id });
	}

	/// A test command that parks the worker, standing in for a hung mount.
	#[cfg(test)]
	pub fn park(state: &State) -> Option<(Receiver<()>, Sender<()>)> {
		let slot = state.file_watches.borrow();
		let watches = slot.as_ref()?;
		let (entered_tx, entered_rx) = flume::bounded(1);
		let (release_tx, release_rx) = flume::bounded(1);
		watches
			.commands
			.send(Command::Park { entered: entered_tx, release: release_rx })
			.ok()?;
		Some((entered_rx, release_tx))
	}

	pub fn changed_files(state: &State) -> usize {
		state
			.file_watches
			.borrow()
			.as_ref()
			.map_or(0, |watches| watches.paths.lock().changed.len())
	}

	pub fn next_changed_file(state: &State) -> Option<String> {
		if state.pausing("file_changed") {
			return None;
		}
		let slot = state.file_watches.borrow();
		let watches = slot.as_ref()?;
		let path = watches.paths.lock().changed.pop_front()?;
		Some(path.to_string_lossy().into_owned())
	}

	pub fn stop(state: &State) {
		let watches = state.file_watches.borrow_mut().take();
		drop(watches);
	}
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod imp {
	use std::{io, rc::Rc};

	use mlua::{AnyUserData, Lua};
	use stencil_i18n::tr;

	use super::State;
	use crate::api::fs::io_error;

	/// File watches are unavailable on this platform.
	pub struct FileWatches;

	/// Raises at once: file watches are unavailable on this platform.
	///
	/// # Errors
	/// Always.
	pub fn watch(_lua: &Lua, state: &Rc<State>, raw: &str) -> mlua::Result<AnyUserData> {
		let resolved = state.resolve(raw);
		let path = std::path::absolute(&resolved).unwrap_or(resolved);
		Err(mlua::Error::runtime(io_error(
			"watch",
			&path,
			io::Error::new(io::ErrorKind::Unsupported, tr!("fs.watch_unsupported")),
		)))
	}

	pub fn unwatch(_state: &State, _raw: &str) {}

	pub fn changed_files(_state: &State) -> usize {
		0
	}

	pub fn next_changed_file(_state: &State) -> Option<String> {
		None
	}

	pub fn stop(state: &State) {
		drop(state.file_watches.take());
	}

	#[cfg(test)]
	pub fn park(_state: &State) -> Option<(flume::Receiver<()>, flume::Sender<()>)> {
		None
	}
}

#[cfg(test)]
mod tests {
	use std::{
		fs,
		path::PathBuf,
		time::{Duration, Instant},
	};

	use mlua::{AnyUserData, Function, Table, Value};
	use stencil_i18n::Locale;
	use stencil_thread::Wake;

	use crate::{
		clock::Clock,
		vm::{Awaitable, Context, Owner, Profile, Setup, Vm},
	};

	const TIMEOUT: Duration = Duration::from_secs(10);

	struct Fixture {
		_tmp: tempfile::TempDir,
		dir:  PathBuf,
		vm:   Vm,
		wake: flume::Receiver<()>,
	}

	fn fixture_with(context: Context) -> Fixture {
		let tmp = tempfile::tempdir().unwrap();
		let dir = tmp.path().join("plugin");
		fs::create_dir_all(&dir).unwrap();
		let (wake, rx) = flume::bounded(1);
		let vm = Vm::new(Setup {
			context,
			owner: Owner {
				id: "watch-test".into(),
				name: "Watch Test".into(),
				dir: dir.clone(),
				..Owner::default()
			},
			profile: Profile::Plugin,
			data: tmp.path().join("data"),
			wake: Wake::Channel(wake),
			clock: Clock::default(),
		})
		.unwrap();
		Fixture { _tmp: tmp, dir, vm, wake: rx }
	}

	fn fixture() -> Fixture {
		fixture_with(Context::Host)
	}

	struct WatchCall {
		_value: AnyUserData,
		id:     u64,
	}

	fn clean_error(error: &str) -> String {
		error
			.lines()
			.next()
			.unwrap_or("")
			.trim_start_matches("runtime error: ")
			.trim_start_matches("callback error: ")
			.to_owned()
	}

	fn call_watch(vm: &Vm, path: &str) {
		let call = try_watch(vm, path).unwrap();
		await_watch_id(vm, call.id, &[]).unwrap();
		drop(call);
	}

	fn try_watch(vm: &Vm, path: &str) -> Result<WatchCall, String> {
		let fs: Table = vm.api().get("fs").unwrap();
		let watch: Function = fs.get("watch").unwrap();
		match watch.call::<AnyUserData>(path) {
			Ok(value) => {
				let id = value.borrow::<Awaitable>().unwrap().id;
				Ok(WatchCall { _value: value, id })
			},
			Err(error) => Err(clean_error(&error.to_string())),
		}
	}

	fn poll_watch(vm: &Vm, id: u64) -> Option<Result<Value, String>> {
		let _ = vm.ready();
		vm.outcome(id)
	}

	fn await_watch_id(vm: &Vm, id: u64, wake: &[flume::Receiver<()>]) -> Result<(), String> {
		let deadline = Instant::now() + TIMEOUT;
		loop {
			if let Some(result) = poll_watch(vm, id) {
				return result.map(|value| assert!(value.is_nil(), "watch settled with {value:?}"));
			}
			let left = deadline.saturating_duration_since(Instant::now());
			assert!(!left.is_zero(), "watch never settled");
			if let Some(wake) = wake.first() {
				let _ = wake.recv_timeout(left.min(Duration::from_millis(50)));
			} else {
				std::thread::sleep(Duration::from_millis(5));
			}
		}
	}

	fn call_unwatch(vm: &Vm, path: &str) {
		let fs: Table = vm.api().get("fs").unwrap();
		let unwatch: Function = fs.get("unwatch").unwrap();
		unwatch.call::<()>(path).unwrap();
	}

	/// Waits for a change naming `expected`, skipping changes to other watched
	/// files.
	fn wait_for_change(vm: &Vm, wake: &flume::Receiver<()>, expected: &std::path::Path) {
		let deadline = Instant::now() + TIMEOUT;
		loop {
			while let Some(path) = vm.next_changed_file() {
				if PathBuf::from(path) == expected {
					return;
				}
			}
			let left = deadline.saturating_duration_since(Instant::now());
			assert!(!left.is_zero(), "no change for {}", expected.display());
			let _ = wake.recv_timeout(left);
		}
	}

	/// Drains changes until the watch has been quiet for a while.
	fn settle_changes(vm: &Vm, wake: &flume::Receiver<()>) {
		let quiet = Duration::from_millis(400);
		loop {
			while vm.next_changed_file().is_some() {}
			if wake.recv_timeout(quiet).is_err() {
				break;
			}
		}
	}

	/// Changes reported within `window`.
	fn changes_within(vm: &Vm, wake: &flume::Receiver<()>, window: Duration) -> Vec<PathBuf> {
		let deadline = Instant::now() + window;
		let mut changes = Vec::new();
		loop {
			while let Some(path) = vm.next_changed_file() {
				changes.push(PathBuf::from(path));
			}
			let left = deadline.saturating_duration_since(Instant::now());
			if left.is_zero() {
				return changes;
			}
			let _ = wake.recv_timeout(left);
		}
	}

	/// Changes reported until one names `expected`, inclusive; `expected` is
	/// the sentinel proving delivery works.
	fn changes_until(
		vm: &Vm,
		wake: &flume::Receiver<()>,
		expected: &std::path::Path,
	) -> Vec<PathBuf> {
		let deadline = Instant::now() + TIMEOUT;
		let mut changes = Vec::new();
		loop {
			while let Some(path) = vm.next_changed_file() {
				let path = PathBuf::from(path);
				let done = path == expected;
				changes.push(path);
				if done {
					return changes;
				}
			}
			let left = deadline.saturating_duration_since(Instant::now());
			assert!(!left.is_zero(), "no change for {}", expected.display());
			let _ = wake.recv_timeout(left);
		}
	}

	impl Fixture {
		fn watch_result(&self, path: &str) -> Result<(), String> {
			match try_watch(&self.vm, path) {
				Ok(call) => {
					let result = await_watch_id(&self.vm, call.id, std::slice::from_ref(&self.wake));
					drop(call);
					result
				},
				Err(error) => Err(error),
			}
		}

		fn watch(&self, path: &str) {
			self
				.watch_result(path)
				.unwrap_or_else(|error| panic!("watch {path}: {error}"));
		}

		fn raw_watch(&self, path: &str) -> WatchCall {
			try_watch(&self.vm, path).unwrap_or_else(|error| panic!("watch {path}: {error}"))
		}

		fn unwatch(&self, path: &str) {
			call_unwatch(&self.vm, path);
		}

		fn poll_watch(&self, id: u64) -> Option<Result<Value, String>> {
			poll_watch(&self.vm, id)
		}

		fn await_watch_id(&self, id: u64) -> Result<(), String> {
			await_watch_id(&self.vm, id, std::slice::from_ref(&self.wake))
		}

		fn wait_for(&self, expected: &std::path::Path) {
			wait_for_change(&self.vm, &self.wake, expected);
		}

		fn settle(&self) {
			settle_changes(&self.vm, &self.wake);
		}

		fn changes_for(&self, window: Duration) -> Vec<PathBuf> {
			changes_within(&self.vm, &self.wake, window)
		}

		fn changes_until(&self, expected: &std::path::Path) -> Vec<PathBuf> {
			changes_until(&self.vm, &self.wake, expected)
		}

		fn wait_queued(&self) {
			let deadline = Instant::now() + TIMEOUT;
			loop {
				if self.vm.changed_files() > 0 {
					return;
				}
				let left = deadline.saturating_duration_since(Instant::now());
				assert!(!left.is_zero(), "no file change arrived");
				let _ = self.wake.recv_timeout(left);
			}
		}
	}

	#[test]
	fn an_in_place_write_reports_the_resolved_absolute_path_without_an_initial_event() {
		let f = fixture();
		fs::write(f.dir.join("one.txt"), "one").unwrap();
		fs::write(f.dir.join("other.txt"), "other").unwrap();
		f.watch("one.txt");
		f.watch("other.txt");
		let other = f.dir.join("other.txt");
		fs::write(&other, "changed").unwrap();
		f.wait_queued();
		assert_eq!(f.vm.changed_files(), 1, "watching fired an initial event");
		assert_eq!(f.vm.next_changed_file(), Some(other.to_string_lossy().into_owned()));
		let one = f.dir.join("one.txt");
		fs::write(&one, "edited").unwrap();
		f.wait_for(&one);
		assert!(one.is_absolute());
	}

	#[test]
	fn atomic_replace_is_reported_and_later_writes_to_the_new_file_report_again() {
		let f = fixture();
		let path = f.dir.join("doc.txt");
		fs::write(&path, "v1").unwrap();
		f.watch("doc.txt");
		let tmp = f.dir.join("doc.tmp");
		fs::write(&tmp, "v2").unwrap();
		fs::rename(&tmp, &path).unwrap();
		f.wait_for(&path);
		f.settle();
		fs::write(&path, "v3").unwrap();
		f.wait_for(&path);
	}

	#[test]
	fn a_missing_file_and_a_file_in_a_missing_folder_report_when_created() {
		let f = fixture();
		f.watch("missing.txt");
		f.watch("missing-folder/inside.txt");
		let missing = f.dir.join("missing.txt");
		fs::write(&missing, "new").unwrap();
		f.wait_for(&missing);
		let inside = f.dir.join("missing-folder/inside.txt");
		fs::create_dir_all(inside.parent().unwrap()).unwrap();
		fs::write(&inside, "new").unwrap();
		f.wait_for(&inside);
	}

	#[test]
	fn a_removed_file_reports() {
		let f = fixture();
		let path = f.dir.join("gone.txt");
		fs::write(&path, "x").unwrap();
		f.watch("gone.txt");
		fs::remove_file(&path).unwrap();
		f.wait_for(&path);
		f.settle();
		fs::write(&path, "y").unwrap();
		f.wait_for(&path);
		f.settle();
		fs::write(&path, "z").unwrap();
		f.wait_for(&path);
	}

	#[cfg(unix)]
	#[test]
	fn a_symlink_reports_the_link_path_for_edits_replaces_removal_and_creation() {
		use std::os::unix::fs::symlink;

		let f = fixture();
		let targets = f.dir.join("targets");
		fs::create_dir_all(&targets).unwrap();

		// An edit through the target.
		let edit_real = targets.join("edit-real.txt");
		fs::write(&edit_real, "a").unwrap();
		let edit_link = f.dir.join("edit-link.txt");
		symlink("targets/edit-real.txt", &edit_link).unwrap();
		f.watch("edit-link.txt");
		fs::write(&edit_real, "b").unwrap();
		f.wait_for(&edit_link);
		f.unwatch("edit-link.txt");

		// An atomic replace of the target.
		let replace_real = targets.join("replace-real.txt");
		fs::write(&replace_real, "a").unwrap();
		let replace_link = f.dir.join("replace-link.txt");
		symlink("targets/replace-real.txt", &replace_link).unwrap();
		f.watch("replace-link.txt");
		let tmp = targets.join("replace.tmp");
		fs::write(&tmp, "b").unwrap();
		fs::rename(&tmp, &replace_real).unwrap();
		f.wait_for(&replace_link);
		f.unwatch("replace-link.txt");

		// The target deleted, then recreated, under one watch.
		let recreate_real = targets.join("recreate-real.txt");
		fs::write(&recreate_real, "a").unwrap();
		let recreate_link = f.dir.join("recreate-link.txt");
		symlink("targets/recreate-real.txt", &recreate_link).unwrap();
		f.watch("recreate-link.txt");
		fs::remove_file(&recreate_real).unwrap();
		f.wait_for(&recreate_link);
		f.settle();
		fs::write(&recreate_real, "b").unwrap();
		f.wait_for(&recreate_link);

		// A dangling link when its target appears.
		let dangling = f.dir.join("dangling.txt");
		symlink("targets/later.txt", &dangling).unwrap();
		f.watch("dangling.txt");
		fs::write(targets.join("later.txt"), "c").unwrap();
		f.wait_for(&dangling);
	}

	#[cfg(unix)]
	#[test]
	fn two_watched_names_of_one_target_both_report_and_unwatching_one_keeps_the_other() {
		use std::os::unix::fs::symlink;

		let f = fixture();
		let real = f.dir.join("real.txt");
		let link = f.dir.join("link.txt");
		fs::write(&real, "a").unwrap();
		symlink("real.txt", &link).unwrap();
		f.watch("real.txt");
		f.watch("link.txt");

		fs::write(&real, "b").unwrap();
		let deadline = Instant::now() + TIMEOUT;
		let mut got = std::collections::BTreeSet::new();
		loop {
			while let Some(path) = f.vm.next_changed_file() {
				got.insert(PathBuf::from(path));
			}
			if got.contains(&real) && got.contains(&link) {
				break;
			}
			let left = deadline.saturating_duration_since(Instant::now());
			assert!(!left.is_zero(), "both names never reported: {got:?}");
			let _ = f.wake.recv_timeout(left);
		}
		f.settle();

		f.unwatch("link.txt");
		fs::write(&real, "c").unwrap();
		f.wait_for(&real);
		let after = f.changes_for(Duration::from_millis(300));
		assert!(after.iter().all(|path| path != &link), "unwatched link reported: {after:?}");
	}

	#[test]
	fn a_directory_raises_not_a_file() {
		let f = fixture();
		fs::create_dir_all(f.dir.join("sub")).unwrap();
		let path = f.dir.join("sub");
		let expected = format!("tern.fs.watch {}: not a file", path.display());
		let error = stencil_i18n::with_locale(Locale::EN, || f.watch_result("sub")).unwrap_err();
		assert_eq!(error, expected);
	}

	#[test]
	fn sixty_four_paths_work_and_the_next_raises_until_one_is_unwatched() {
		let f = fixture();
		for i in 0..64 {
			let name = format!("file-{i}.txt");
			fs::write(f.dir.join(&name), "x").unwrap();
			f.watch(&name);
		}
		f.watch("file-0.txt");
		let extra = "file-64.txt";
		fs::write(f.dir.join(extra), "x").unwrap();
		let error = stencil_i18n::with_locale(Locale::EN, || try_watch(&f.vm, extra).err().unwrap());
		let expected = format!(
			"tern.fs.watch {}: at most 64 files can be watched per plugin",
			f.dir.join(extra).display()
		);
		assert_eq!(error, expected);

		f.unwatch("file-0.txt");
		f.watch(extra);
	}

	#[test]
	fn a_burst_of_writes_becomes_one_queued_change() {
		let f = fixture();
		let path = f.dir.join("burst.txt");
		fs::write(&path, "").unwrap();
		f.watch("burst.txt");
		for i in 0..16 {
			fs::write(&path, format!("{i}")).unwrap();
		}
		f.wait_queued();
		assert_eq!(f.vm.changed_files(), 1);
		assert_eq!(f.vm.next_changed_file(), Some(path.to_string_lossy().into_owned()));
	}

	#[test]
	fn unwatch_drops_a_queued_change_and_nothing_comes_after() {
		let f = fixture();
		let watched = f.dir.join("watched.txt");
		let sentinel = f.dir.join("sentinel.txt");
		fs::write(&watched, "a").unwrap();
		fs::write(&sentinel, "a").unwrap();
		f.watch("watched.txt");
		f.watch("sentinel.txt");

		fs::write(&watched, "b").unwrap();
		f.wait_queued();
		assert_eq!(f.vm.changed_files(), 1);
		f.unwatch("watched.txt");
		assert_eq!(f.vm.changed_files(), 0);
		assert_eq!(f.vm.next_changed_file(), None);

		fs::write(&watched, "c").unwrap();
		fs::write(&sentinel, "b").unwrap();
		f.wait_for(&sentinel);
		let after = f.changes_for(Duration::from_millis(300));
		assert!(after.iter().all(|path| path != &watched), "unwatched file reported: {after:?}");
	}

	#[test]
	fn stopping_and_dropping_watches_stops_wakes() {
		let Fixture { _tmp, dir, vm, wake } = fixture();
		let path = dir.join("watched.txt");
		fs::write(&path, "a").unwrap();
		call_watch(&vm, "watched.txt");
		fs::write(&path, "b").unwrap();
		wait_for_change(&vm, &wake, &path);
		settle_changes(&vm, &wake);
		vm.stop_file_watches();
		while wake.try_recv().is_ok() {}
		fs::write(&path, "c").unwrap();
		assert_eq!(vm.changed_files(), 0);
		assert!(
			wake.recv_timeout(Duration::from_millis(300)).is_err(),
			"a stopped watch woke the VM"
		);

		call_watch(&vm, "watched.txt");
		fs::write(&path, "d").unwrap();
		wait_for_change(&vm, &wake, &path);
		settle_changes(&vm, &wake);
		drop(vm);
		fs::write(&path, "e").unwrap();
		assert!(wake.recv_timeout(Duration::from_millis(300)).is_err(), "a dropped VM was woken");
	}

	#[test]
	fn a_blocked_destination_never_blocks_watch_unwatch_or_drop() {
		// The test-only park command stands in for a hung mount by holding the
		// watch worker on a channel.
		let f = fixture_with(Context::Window);
		let base = f.dir.join("base.txt");
		fs::write(&base, "a").unwrap();
		f.watch("base.txt");
		let (entered, release) = f.vm.park_file_watches().expect("file watch worker");
		entered.recv_timeout(TIMEOUT).unwrap();

		let blocked = f.dir.join("blocked.txt");
		fs::write(&blocked, "a").unwrap();
		let started = Instant::now();
		let call = f.raw_watch("blocked.txt");
		assert!(started.elapsed() < Duration::from_secs(1), "watch waited for the parked worker");
		assert!(f.poll_watch(call.id).is_none(), "watch settled while the worker was parked");
		let started = Instant::now();
		f.unwatch("blocked.txt");
		assert!(started.elapsed() < Duration::from_secs(1), "unwatch waited for the parked worker");
		assert!(
			matches!(f.poll_watch(call.id), Some(Ok(Value::Nil))),
			"a pending watch did not settle on unwatch"
		);
		release.send(()).unwrap();

		// After release a watch settles and works.
		f.watch("blocked.txt");
		fs::write(&blocked, "b").unwrap();
		f.wait_for(&blocked);

		// Dropping a VM while its worker is parked returns at once too.
		let g = fixture_with(Context::Window);
		let other = g.dir.join("other.txt");
		fs::write(&other, "a").unwrap();
		g.watch("other.txt");
		let (entered, release) = g.vm.park_file_watches().expect("file watch worker");
		entered.recv_timeout(TIMEOUT).unwrap();
		let call = g.raw_watch("other2.txt");
		assert!(g.poll_watch(call.id).is_none());
		let started = Instant::now();
		drop(g.vm);
		assert!(
			started.elapsed() < Duration::from_secs(1),
			"dropping the VM waited for the parked worker"
		);
		release.send(()).unwrap();
		drop(call);
	}

	#[test]
	fn rewatch_before_a_batch_does_not_report_the_old_change() {
		let f = fixture();
		let watched = f.dir.join("watched.txt");
		let sentinel = f.dir.join("sentinel.txt");
		fs::write(&watched, "a").unwrap();
		fs::write(&sentinel, "a").unwrap();
		f.watch("watched.txt");
		f.watch("sentinel.txt");

		fs::write(&watched, "b").unwrap();
		f.unwatch("watched.txt");
		f.watch("watched.txt");

		fs::write(&sentinel, "b").unwrap();
		let mut seen = f.changes_until(&sentinel);
		seen.extend(f.changes_for(Duration::from_millis(300)));
		assert!(
			seen.iter().all(|path| path != &watched),
			"old change reached the new watch: {seen:?}"
		);

		fs::write(&watched, "c").unwrap();
		f.wait_for(&watched);
	}

	#[test]
	fn a_missing_path_becoming_a_directory_is_not_reported_until_it_is_a_file() {
		let f = fixture();
		let path = f.dir.join("becomes.txt");
		let sentinel = f.dir.join("sentinel.txt");
		fs::write(&sentinel, "a").unwrap();
		f.watch("sentinel.txt");
		f.watch("becomes.txt");

		fs::create_dir(&path).unwrap();
		fs::write(&sentinel, "b").unwrap();
		let mut seen = f.changes_until(&sentinel);
		seen.extend(f.changes_for(Duration::from_millis(300)));
		assert!(seen.iter().all(|changed| changed != &path), "directory creation reported: {seen:?}");

		fs::remove_dir(&path).unwrap();
		fs::write(&path, "x").unwrap();
		f.wait_for(&path);
	}

	#[test]
	fn repeated_watches_while_pending_settle_together_or_fail_together() {
		let f = fixture();
		let base = f.dir.join("base.txt");
		fs::write(&base, "a").unwrap();
		let twice = f.dir.join("twice.txt");
		fs::write(&twice, "a").unwrap();
		f.watch("base.txt");

		let (entered, release) = f.vm.park_file_watches().expect("file watch worker");
		entered.recv_timeout(TIMEOUT).unwrap();
		let first = f.raw_watch("twice.txt");
		let second = f.raw_watch("twice.txt");
		assert!(f.poll_watch(first.id).is_none());
		assert!(f.poll_watch(second.id).is_none());
		release.send(()).unwrap();
		assert_eq!(f.await_watch_id(first.id), Ok(()));
		assert_eq!(f.await_watch_id(second.id), Ok(()));

		fs::create_dir_all(f.dir.join("sub")).unwrap();
		let (entered, release) = f.vm.park_file_watches().expect("file watch worker");
		entered.recv_timeout(TIMEOUT).unwrap();
		let (first, second) =
			stencil_i18n::with_locale(Locale::EN, || (f.raw_watch("sub"), f.raw_watch("sub")));
		release.send(()).unwrap();
		let expected = format!("tern.fs.watch {}: not a file", f.dir.join("sub").display());
		assert_eq!(f.await_watch_id(first.id), Err(expected.clone()));
		assert_eq!(f.await_watch_id(second.id), Err(expected));
	}

	#[test]
	fn unwatch_while_pending_settles_and_frees_a_place() {
		let f = fixture();
		for i in 0..64 {
			let name = format!("fill-{i}.txt");
			fs::write(f.dir.join(&name), "x").unwrap();
			f.watch(&name);
		}
		let (entered, release) = f.vm.park_file_watches().expect("file watch worker");
		entered.recv_timeout(TIMEOUT).unwrap();
		f.unwatch("fill-0.txt");
		let pending = f.dir.join("pending.txt");
		fs::write(&pending, "a").unwrap();
		let call = f.raw_watch("pending.txt");
		assert!(f.poll_watch(call.id).is_none());

		let extra = "extra.txt";
		fs::write(f.dir.join(extra), "x").unwrap();
		let error = stencil_i18n::with_locale(Locale::EN, || f.watch_result(extra)).unwrap_err();
		assert_eq!(
			error,
			format!(
				"tern.fs.watch {}: at most 64 files can be watched per plugin",
				f.dir.join(extra).display()
			)
		);

		let started = Instant::now();
		f.unwatch("pending.txt");
		assert!(started.elapsed() < Duration::from_secs(1));
		assert_eq!(f.await_watch_id(call.id), Ok(()));
		let extra_call = f.raw_watch(extra);
		release.send(()).unwrap();
		assert_eq!(f.await_watch_id(extra_call.id), Ok(()));

		fs::write(&pending, "b").unwrap();
		let sentinel = f.dir.join("fill-1.txt");
		fs::write(&sentinel, "b").unwrap();
		let mut seen = f.changes_until(&sentinel);
		seen.extend(f.changes_for(Duration::from_millis(300)));
		assert!(
			seen.iter().all(|path| path != &pending),
			"unwatched pending file reported: {seen:?}"
		);
	}
}
