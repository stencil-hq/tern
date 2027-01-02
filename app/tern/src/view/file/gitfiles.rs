//! Ignore and attributes files and GitHub workflows: what their views
//! measure and fetch through the window.
//!
//! A rules file's census (what each rule matches in the worktree) runs on a
//! worker while a view shows it (a block's, a peek's or a Files block's
//! preview's, [`viewed`]), again once its text settles after a change or its
//! repository changes, a newer one cancelling the one under way.
//! "Check a path" and an action's tags are answered off the UI thread too;
//! a workflow's runs are fetched when its form shows and polled while a run
//! is in progress. Every answer reaches its view as a
//! [`stencil_editor::data::Feed`].

use std::sync::{
	Arc,
	atomic::{AtomicBool, Ordering as AtomicOrdering},
};

use stencil_data::{
	rules::{Facts, Flavor},
	workflow::{Runs, Status},
};
use stencil_editor::{GitOp, data::Feed};

use super::*;

/// How long text must rest after a change before the census runs again
/// (ms).
const SETTLE_MS: f64 = 500.0;
/// How often a workflow's runs are asked again while one is in progress
/// (ms).
const POLL_MS: f64 = 30_000.0;
/// How long a census may walk ignored folders before its figures become
/// lower bounds.
#[cfg(desktop)]
const BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// The window's rules files and workflows under way ([`Files::probes`]).
#[derive(Default)]
pub(super) struct GitFiles {
	/// Per rules file shown, its census.
	census:    HashMap<CensusKey, Census>,
	/// Per shown workflow block, its runs' polling.
	polls:     HashMap<u64, Poll>,
	/// One-shot answers on their way to file views (path checks, tags,
	/// runs).
	answers:   Vec<(u64, flume::Receiver<Feed>)>,
	/// Synthetic runs by workflow file (`data workflow-runs`): they answer
	/// instead of GitHub.
	synthetic: HashMap<PathBuf, Runs>,
}

/// What a census measures for: a file in a view, as loaded there. A view
/// that moves to another file, or loads the same one anew, starts over.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CensusKey {
	/// The view's id ([`Viewed::id`]).
	view: u64,
	/// Which load of it ([`Viewed::load`]).
	load: u64,
	/// The rules file.
	path: PathBuf,
}

/// A shown rules file's census.
struct Census {
	/// The latest census asked for.
	generation: u64,
	/// The document version it measured.
	text:       u64,
	/// The repository it measured in (learned from the first answer), and
	/// that repository's version then.
	repo:       Option<(stencil_git::repos::Place, u64)>,
	/// Stops the census under way.
	cancel:     Arc<AtomicBool>,
	/// Its answer: the facts and the repository's root.
	rx:         Option<flume::Receiver<(Facts, Option<PathBuf>)>>,
	/// The text changed: run again at this time (app ms).
	due:        Option<f64>,
}

/// A workflow block's runs.
#[derive(Default)]
struct Poll {
	/// A fetch is under way.
	fetching: bool,
	/// Ask again at this time (app ms): a run was in progress.
	next:     Option<f64>,
}

/// Keeps the rules files and workflow blocks shown fed: those of the
/// `visible` panes and the open peek's. Whether frames should keep coming
/// (never: timers wake the window).
pub(super) fn tick(app: &mut Tern, visible: &[u64]) -> bool {
	answers(app);
	let now = app.ui.now;
	let census: Vec<(CensusKey, Viewed)> = visible
		.iter()
		.copied()
		.chain([crate::view::quicklook::BLOCK])
		.filter(|&id| {
			viewer(app, id)
				.and_then(|handle| handle.view(&app.ui))
				.is_some_and(|view| view.mode() == Mode::Rules)
		})
		.filter_map(|id| viewed(app, id))
		.filter(|shown| crate::session::hosts::on_this_machine(shown.file.host))
		.map(|shown| {
			let path = shown.file.path.clone();
			(CensusKey { view: shown.id, load: shown.load, path }, shown)
		})
		.collect();
	let mut workflows = Vec::new();
	for &id in visible {
		let Some(block) = app.session.pane(id).and_then(Pane::file) else {
			continue;
		};
		if !crate::session::hosts::on_this_machine(block.file.host) {
			continue;
		}
		if (block.kind, block.mode) == (Kind::Manifest, Mode::Form) && is_workflow(&block.file.path) {
			workflows.push((id, block.file.path.clone()));
		}
	}
	let files = &mut app.files.probes;
	files.census.retain(|key, c| {
		let keep = census.iter().any(|(shown, _)| shown == key);
		if !keep {
			c.cancel.store(true, AtomicOrdering::Relaxed);
		}
		keep
	});
	files
		.polls
		.retain(|id, _| workflows.iter().any(|(shown, _)| shown == id));
	for (key, shown) in census {
		run_census(app, key, &shown, now);
	}
	for (id, path) in workflows {
		poll_runs(app, id, &path, now);
	}
	false
}

/// Whether `path` is a GitHub Actions workflow (`.github/workflows/*.yml`).
fn is_workflow(path: &Path) -> bool {
	let name = |depth: usize| {
		path
			.ancestors()
			.nth(depth)
			.and_then(Path::file_name)
			.and_then(|n| n.to_str())
	};
	path.extension().is_some_and(|e| e == "yml" || e == "yaml")
		&& name(1) == Some("workflows")
		&& name(2) == Some(".github")
}

/// Hands every answer that arrived to its view.
fn answers(app: &mut Tern) {
	let now = app.ui.now;
	let git = &mut app.files.probes;
	let mut arrived = Vec::new();
	let mut wake = None;
	git.answers.retain(|(id, rx)| match rx.try_recv() {
		Ok(feed) => {
			if let Feed::Runs(runs) = &feed
				&& let Some(poll) = git.polls.get_mut(id)
			{
				poll.fetching = false;
				poll.next = in_progress(runs).then_some(now + POLL_MS);
				wake = poll.next;
			}
			arrived.push((*id, feed));
			false
		},
		Err(flume::TryRecvError::Empty) => true,
		Err(flume::TryRecvError::Disconnected) => {
			if let Some(poll) = git.polls.get_mut(id) {
				poll.fetching = false;
			}
			false
		},
	});
	for (id, feed) in arrived {
		if let Some(handle) = viewer(app, id) {
			handle.with_view(&mut app.ui, |ui, view| view.feed(ui, feed));
		}
	}
	if let Some(at) = wake {
		app.ui.wake_at(at);
	}
}

/// Whether one of `runs` is queued or running.
fn in_progress(runs: &Runs) -> bool {
	runs
		.runs
		.first()
		.is_some_and(|r| matches!(r.status, Status::Queued | Status::Running))
}

/// Feeds the rules view `shown` its census once it arrives, and starts
/// another when its text settled after a change or its repository changed.
fn run_census(app: &mut Tern, key: CensusKey, shown: &Viewed, now: f64) {
	let Some(flavor) = Flavor::from_path(&key.path) else {
		return;
	};
	let Some(source) = &shown.source else {
		return;
	};
	let mut version = None;
	source.with_doc(&mut |doc| version = doc.map(|doc| doc.version));
	let Some(version) = version else {
		return;
	};
	// The answer of the census under way.
	let mut opened = None;
	if let Some(c) = app.files.probes.census.get_mut(&key)
		&& let Some(rx) = &c.rx
	{
		match rx.try_recv() {
			Ok((facts, root)) => {
				c.rx = None;
				if facts.generation == c.generation {
					if c.repo.is_none() {
						opened = root;
					}
					shown
						.handle
						.with_view(&mut app.ui, |ui, view| view.feed(ui, Feed::Rules(facts)));
				}
			},
			Err(flume::TryRecvError::Empty) => {},
			Err(flume::TryRecvError::Disconnected) => c.rx = None,
		}
	}
	// Its repository, watched from now on: a change there measures again.
	if let Some(root) = opened {
		let place = stencil_git::repos::Place::local(root);
		if let stencil_git::repos::Opening::Open(place) = app.session.repos.open(&place) {
			let version = app.session.repos.get(&place).map_or(0, |r| r.version);
			if let Some(c) = app.files.probes.census.get_mut(&key) {
				c.repo = Some((place, version));
			}
		}
	}
	let repo_now = app
		.files
		.probes
		.census
		.get(&key)
		.and_then(|c| c.repo.as_ref())
		.and_then(|(place, _)| app.session.repos.get(place).map(|r| r.version));
	let start = match app.files.probes.census.get_mut(&key) {
		None => true,
		Some(c) => {
			if c.text != version && c.due.is_none() {
				c.due = Some(now + SETTLE_MS);
				app.ui.wake_at(now + SETTLE_MS);
			}
			let settled = c.due.is_some_and(|due| now >= due);
			let moved = c
				.repo
				.as_ref()
				.zip(repo_now)
				.is_some_and(|((_, seen), now)| *seen != now);
			if let (Some((_, seen)), Some(now)) = (c.repo.as_mut(), repo_now) {
				*seen = now;
			}
			settled || moved
		},
	};
	if !start {
		return;
	}
	let mut text = String::new();
	source.with_doc(&mut |doc| text = doc.map_or_default(|doc| doc.text.to_string()));
	let waker = app.files.waker.clone();
	let path = key.path.clone();
	let census = app
		.files
		.probes
		.census
		.entry(key)
		.or_insert_with(|| Census {
			generation: 0,
			text:       version,
			repo:       None,
			cancel:     Arc::new(AtomicBool::new(false)),
			rx:         None,
			due:        None,
		});
	census.cancel.store(true, AtomicOrdering::Relaxed);
	census.cancel = Arc::new(AtomicBool::new(false));
	census.generation += 1;
	census.text = version;
	census.due = None;
	let (tx, rx) = flume::bounded(1);
	census.rx = Some(rx);
	spawn_census(path, text, flavor, census.generation, census.cancel.clone(), tx, waker);
}

/// Measures rules file `path` (its `text`) on a worker: in its repository,
/// else on its own patterns under its folder.
#[cfg(desktop)]
fn spawn_census(
	path: PathBuf,
	text: String,
	flavor: Flavor,
	generation: u64,
	cancel: Arc<AtomicBool>,
	tx: flume::Sender<(Facts, Option<PathBuf>)>,
	waker: stencil_thread::Wake,
) {
	stencil_thread::pool(stencil_thread::Qos::Utility).spawn(move || {
		let _span =
			tracing::debug_span!("rules_census", path = %path.display(), generation).entered();
		let repo = path
			.parent()
			.and_then(|dir| stencil_vcs::git::GitRepo::discover(dir).ok().flatten());
		let (facts, root) = match &repo {
			Some(repo) => match repo.census(&path, &text, flavor, generation, &cancel, BUDGET) {
				Ok(facts) => (facts, Some(repo.root().to_path_buf())),
				Err(error) => {
					tracing::debug!(%error, "rules census failed");
					return;
				},
			},
			None => (
				stencil_vcs::git::census_standalone(&path, &text, flavor, generation, &cancel, BUDGET),
				None,
			),
		};
		if !cancel.load(AtomicOrdering::Relaxed) && tx.send((facts, root)).is_ok() {
			waker.wake();
		}
	});
}

/// No worktree to measure here.
#[cfg(not(desktop))]
fn spawn_census(
	_path: PathBuf,
	_text: String,
	_flavor: Flavor,
	_generation: u64,
	_cancel: Arc<AtomicBool>,
	_tx: flume::Sender<(Facts, Option<PathBuf>)>,
	_waker: stencil_thread::Wake,
) {
}

/// Asks for workflow block `id`'s runs when it shows, and again every
/// [`POLL_MS`] while a run is in progress: synthetic runs when a scenario
/// fed some, else GitHub when the window may go online.
fn poll_runs(app: &mut Tern, id: u64, path: &Path, now: f64) {
	let Tern { ui, stage, files, .. } = app;
	let git = &mut files.probes;
	let fresh = !git.polls.contains_key(&id);
	let poll = git.polls.entry(id).or_default();
	let due = poll.next.is_some_and(|at| now >= at);
	if poll.fetching || !(fresh || due) {
		return;
	}
	poll.next = None;
	// A scenario's runs: fed once, never polled.
	if let Some(runs) = synthetic_for(&git.synthetic, path).cloned() {
		if let Some(handle) = stage.registered::<stencil_editor::FileHandle>(id).copied() {
			handle.with_view(ui, |ui, view| view.feed(ui, Feed::Runs(runs)));
		}
		return;
	}
	if !data::online(&app.session) {
		return;
	}
	let Some(cache) = data::cache_dir() else {
		return;
	};
	poll.fetching = true;
	let (tx, rx) = flume::bounded(1);
	git.answers.push((id, rx));
	fetch_runs(path.to_path_buf(), cache, tx, files.waker.clone());
}

/// The synthetic runs fed for `path` (compared canonically: a scenario
/// names the staged copy, the block its resolved path).
fn synthetic_for<'a>(synthetic: &'a HashMap<PathBuf, Runs>, path: &Path) -> Option<&'a Runs> {
	if synthetic.is_empty() {
		return None;
	}
	synthetic.get(path).or_else(|| {
		let canonical = dunce::canonicalize(path).ok()?;
		synthetic.get(&canonical)
	})
}

/// Fetches workflow file `path`'s latest runs from GitHub on a worker.
#[cfg(desktop)]
fn fetch_runs(path: PathBuf, cache: PathBuf, tx: flume::Sender<Feed>, waker: stencil_thread::Wake) {
	stencil_thread::pool(stencil_thread::Qos::Utility).spawn(move || {
		let _span = tracing::debug_span!("workflow_runs", path = %path.display()).entered();
		let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
			return;
		};
		// `.github/workflows/<file>` sits in the repository's root.
		let root = path.ancestors().nth(3).unwrap_or(&path);
		let Some((owner, repo)) = origin(root).and_then(|url| stencil_git::forge::github_repo(&url))
		else {
			let _ = tx.send(Feed::Runs(Runs::default()));
			waker.wake();
			return;
		};
		let token = stencil_git::forge::github_token();
		let fetch = stencil_data::net::Fetch {
			cache:   &cache,
			max_age: std::time::Duration::from_secs(20),
			online:  true,
		};
		let runs = match stencil_git::actions::runs(&owner, &repo, name, token.as_deref(), fetch) {
			Ok(mut runs) => {
				runs.signed_in = token.is_some();
				runs
			},
			Err(error) => {
				tracing::debug!(%error, "cannot fetch workflow runs");
				Runs {
					repo: Some(format!("{owner}/{repo}")),
					signed_in: token.is_some(),
					..Runs::default()
				}
			},
		};
		if tx.send(Feed::Runs(runs)).is_ok() {
			waker.wake();
		}
	});
}

/// Nothing to fetch from here.
#[cfg(not(desktop))]
fn fetch_runs(
	_path: PathBuf,
	_cache: PathBuf,
	_tx: flume::Sender<Feed>,
	_waker: stencil_thread::Wake,
) {
}

/// The URL of the `origin` remote of the repository at `root`.
#[cfg(desktop)]
fn origin(root: &Path) -> Option<String> {
	let out = std::process::Command::new("git")
		.args(["remote", "get-url", "origin"])
		.current_dir(root)
		.stderr(std::process::Stdio::null())
		.output()
		.ok()?;
	let url = String::from_utf8(out.stdout).ok()?;
	let url = url.trim();
	(out.status.success() && !url.is_empty()).then(|| url.to_owned())
}

/// Checks path `rel` (relative to the folder of view `id`'s rules file)
/// against the rules in effect there; the verdict goes to its view.
pub(super) fn check_path(app: &mut Tern, id: u64, rel: &str) {
	let Some(FileRef { host, path: file }) = viewed(app, id).map(|shown| shown.file) else {
		return;
	};
	if !crate::session::hosts::on_this_machine(host) {
		return;
	}
	let Some(flavor) = Flavor::from_path(&file) else {
		return;
	};
	let (tx, rx) = flume::bounded(1);
	app.files.probes.answers.push((id, rx));
	spawn_check(file, flavor, rel.to_owned(), tx, app.files.waker.clone());
}

/// Answers a path check on a worker.
#[cfg(desktop)]
fn spawn_check(
	file: PathBuf,
	flavor: Flavor,
	rel: String,
	tx: flume::Sender<Feed>,
	waker: stencil_thread::Wake,
) {
	stencil_thread::pool(stencil_thread::Qos::User).spawn(move || {
		let dir = file.parent().unwrap_or(&file);
		let repo = stencil_vcs::git::GitRepo::discover(dir).ok().flatten();
		let verdict = repo
			.and_then(|repo| {
				repo
					.check_path(&file, flavor, &rel)
					.inspect_err(|error| tracing::debug!(%error, "cannot check a path"))
					.ok()
			})
			// Outside a repository (or when git cannot say): only whether it
			// is there.
			.unwrap_or_else(|| stencil_data::rules::Verdict {
				exists: dir.join(&rel).exists(),
				path: rel,
				..stencil_data::rules::Verdict::default()
			});
		if tx.send(Feed::Verdict(verdict)).is_ok() {
			waker.wake();
		}
	});
}

/// No worktree to check here.
#[cfg(not(desktop))]
fn spawn_check(
	_file: PathBuf,
	_flavor: Flavor,
	_rel: String,
	_tx: flume::Sender<Feed>,
	_waker: stencil_thread::Wake,
) {
}

/// Asks for the tags of action repository `repo` (`owner/repo`) for block
/// `id`'s workflow, when the window may go online.
pub(super) fn action_tags(app: &mut Tern, id: u64, repo: &str) {
	if !super::data::online(&app.session) {
		return;
	}
	let (tx, rx) = flume::bounded(1);
	app.files.probes.answers.push((id, rx));
	spawn_tags(repo.to_owned(), tx, app.files.waker.clone());
}

/// Lists an action repository's tags on a worker.
#[cfg(desktop)]
fn spawn_tags(repo: String, tx: flume::Sender<Feed>, waker: stencil_thread::Wake) {
	stencil_thread::pool(stencil_thread::Qos::Utility).spawn(
		move || match stencil_git::actions::tags(&repo) {
			Ok(tags) => {
				if tx.send(Feed::Tags(tags)).is_ok() {
					waker.wake();
				}
			},
			Err(error) => tracing::debug!(%error, repo, "cannot list an action's tags"),
		},
	);
}

/// Nothing to ask from here.
#[cfg(not(desktop))]
fn spawn_tags(_repo: String, _tx: flume::Sender<Feed>, _waker: stencil_thread::Wake) {}

/// Carries out `op` for view `id`'s rules file in its repository: untracking
/// asks first, listing the paths. The census measures again once the
/// repository changed.
pub(super) fn git_op(app: &mut Tern, id: u64, op: GitOp) {
	let Some(FileRef { host, path }) = viewed(app, id).map(|shown| shown.file) else {
		return;
	};
	let Some(root) = path
		.parent()
		.filter(|_| crate::session::hosts::on_this_machine(host))
		.and_then(crate::gitinfo::root_of)
	else {
		return;
	};
	let place = stencil_git::repos::Place::local(dunce::canonicalize(&root).unwrap_or(root));
	match op {
		GitOp::Untrack(paths) if !paths.is_empty() => confirm_untrack(app, place, paths),
		GitOp::Untrack(_) => {},
		GitOp::LfsTrack(pattern) => run_op(app, &place, stencil_git::ops::Op::LfsTrack(pattern)),
		GitOp::LfsUntrack(pattern) => {
			run_op(app, &place, stencil_git::ops::Op::LfsUntrack(pattern));
		},
	}
}

/// Runs `op` in the repository at `place`.
fn run_op(app: &mut Tern, place: &stencil_git::repos::Place, op: stencil_git::ops::Op) {
	if let stencil_git::repos::Opening::Open(root) = app.session.repos.open(place) {
		app.session.repos.run(&root, op);
	} else {
		app.session.repos.run(place, op);
	}
	app.render();
}

/// How many paths the untrack question names before "and N more".
const NAMED: usize = 8;

/// Asks before untracking `paths` (they stay on disk), then does.
fn confirm_untrack(app: &mut Tern, place: stencil_git::repos::Place, paths: Vec<String>) {
	let mut listed = paths
		.iter()
		.take(NAMED)
		.cloned()
		.collect::<Vec<_>>()
		.join("\n");
	if paths.len() > NAMED {
		listed.push('\n');
		listed.push_str(&stencil_i18n::tr!(
			"files_carly.file_rules.and_count_more",
			count = paths.len() - NAMED
		));
	}
	let message = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(stencil_i18n::tr!("files_carly.file_rules.untrack").into_owned()),
		message:  stencil_i18n::tr!(
			"files_carly.file_rules.stop_tracking_count",
			count = paths.len()
		),
		detail:   Some(format!(
			"{listed}\n\n{}",
			stencil_i18n::tr!("files_carly.file_rules.untrack_detail")
		)),
		buttons:  vec![
			stencil_i18n::tr!("files_carly.file_rules.stop_tracking").into_owned(),
			stencil_i18n::tr!("files_carly.file_close.cancel").into_owned(),
		],
		default:  0,
		cancel:   Some(1),
		checkbox: None,
	};
	crate::view::ask::message_box_then(app, message, move |app: &mut Tern, result| {
		if matches!(result, DialogResult::Message { button: 0, .. }) {
			run_op(app, &place, stencil_git::ops::Op::Untrack(paths));
		}
	});
}

/// Feeds `runs` to the workflow at `path` instead of GitHub (scenarios):
/// shown blocks of it take them at their next tick.
pub(in crate::view) fn set_synthetic_runs(app: &mut Tern, path: PathBuf, runs: Runs) {
	let path = dunce::canonicalize(&path).unwrap_or(path);
	app.files.probes.synthetic.insert(path, runs);
	app.files.probes.polls.clear();
	app.render();
}

/// Synthetic runs from a scenario's JSON: `{ "repo": "o/r", "signed_in":
/// bool, "runs": [{ "id", "number", "status", "branch", "event", "ago"
/// (seconds before now) or "started" (RFC 3339), "seconds", "url" }],
/// "jobs": [{ "name", "job", "status", "seconds", "url", "log", "steps":
/// [{ "number", "name", "status", "seconds" }] }] }`. Statuses: `queued`,
/// `running`, `success`, `failure`, `cancelled`, `skipped`.
pub(in crate::view) fn parse_runs(json: &str) -> Result<Runs, String> {
	use serde_json::Value;
	use stencil_data::workflow::{JobRun, Run, StepRun};
	let value: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
	let text = |v: &Value, key: &str| {
		v.get(key)
			.and_then(Value::as_str)
			.unwrap_or_default()
			.to_owned()
	};
	let number = |v: &Value, key: &str| v.get(key).and_then(Value::as_u64);
	let status = |v: &Value| -> Result<Status, String> {
		Ok(match v.get("status").and_then(Value::as_str).unwrap_or("success") {
			"queued" => Status::Queued,
			"running" | "in_progress" => Status::Running,
			"success" => Status::Success,
			"failure" => Status::Failure,
			"cancelled" => Status::Cancelled,
			"skipped" => Status::Skipped,
			other => return Err(format!("unknown status {other:?}")),
		})
	};
	let list = |v: &Value, key: &str| {
		v.get(key)
			.and_then(Value::as_array)
			.cloned()
			.unwrap_or_default()
	};
	let now = jiff::Timestamp::now();
	let mut runs = Vec::new();
	for r in list(&value, "runs") {
		let started = match (number(&r, "ago"), r.get("started").and_then(Value::as_str)) {
			(Some(ago), _) => now
				.checked_sub(jiff::SignedDuration::from_secs(ago.cast_signed()))
				.ok(),
			(None, Some(at)) => Some(at.parse().map_err(|e: jiff::Error| e.to_string())?),
			(None, None) => None,
		};
		runs.push(Run {
			id: number(&r, "id").unwrap_or_default(),
			number: number(&r, "number").unwrap_or_default(),
			status: status(&r)?,
			branch: text(&r, "branch"),
			event: text(&r, "event"),
			started,
			seconds: number(&r, "seconds"),
			url: text(&r, "url"),
		});
	}
	let mut jobs = Vec::new();
	for j in list(&value, "jobs") {
		let mut steps = Vec::new();
		for s in list(&j, "steps") {
			steps.push(StepRun {
				number:  number(&s, "number")
					.and_then(|n| u32::try_from(n).ok())
					.unwrap_or_default(),
				name:    text(&s, "name"),
				status:  status(&s)?,
				seconds: number(&s, "seconds"),
			});
		}
		jobs.push(JobRun {
			name: text(&j, "name"),
			job: j.get("job").and_then(Value::as_str).map(str::to_owned),
			status: status(&j)?,
			seconds: number(&j, "seconds"),
			steps,
			log: j.get("log").and_then(Value::as_str).map(str::to_owned),
			url: text(&j, "url"),
		});
	}
	Ok(Runs {
		repo: value.get("repo").and_then(Value::as_str).map(str::to_owned),
		runs,
		jobs,
		signed_in: value
			.get("signed_in")
			.and_then(Value::as_bool)
			.unwrap_or(false),
	})
}
