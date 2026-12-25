//! Updating a remote host from the window.
//!
//! Settings › Hosts shows Update on a connected host whose Tern is older than
//! this one, or on every host a development build could update
//! ([`Service::upgrade`]), and so does the
//! palette's Update remote host… ([`super::Pick::Update`]).
//!
//! A service updates over its link ([`HostUpdate`]), signed in to Stencil or
//! not: the host downloads and installs the newest build of its target (a
//! user's own service the one this machine resolved, the system service the
//! one it fetches itself) and its service starts again as it.
//! Windows share one run per remote address. The host's row says how the
//! download goes, a toast how it ended, and once the link reconnects to the
//! new build the old outcome goes away. A service from before it updated
//! over the link gets a tab on the host running
//! `tern remote update` (with `sudo`, which asks for the password, for the
//! system service).

use std::{
	cell::RefCell,
	rc::Rc,
	sync::{Arc, Weak},
};

use parking_lot::Mutex;
use stencil_hash::HashMap;
use stencil_i18n::tr;
use stencil_kit::ToastLevel;
use stencil_thread::Wake;

use super::Tern;
use crate::{
	daemon::remote::{HostUpdate, Service, UpdateEvent, Upgrade},
	session::hosts::{Host, HostId, HostState},
	view::services::Capability,
};

/// What a host's update shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
	/// Under way: what the host is doing.
	Running(String),
	/// The host installed Tern `version`; its service is starting again as
	/// it (until its link says so, the host offers no update).
	Installed(String),
	/// Why it failed (Update tries again).
	Failed(String),
}

/// One update and its last known outcome.
struct Run {
	engine:        Option<HostUpdate>,
	status:        Option<Status>,
	source_commit: String,
	failed_target: Option<String>,
	requester:     Weak<Wake>,
	notice:        Option<Notice>,
}

/// An outcome to toast in the requesting window.
enum Notice {
	Installed(String),
	Current(String),
	Failed(String),
}

impl Run {
	fn apply(&mut self, event: UpdateEvent) {
		let (status, notice) = match event {
			UpdateEvent::Downloading { build, downloaded, size } => {
				self.status = Some(Status::Running(downloading(&build, downloaded, size)));
				return;
			},
			UpdateEvent::Installed(build) => {
				let version = build.split(' ').next().unwrap_or_default().to_owned();
				(Some(Status::Installed(version)), Notice::Installed(build))
			},
			UpdateEvent::Current(build) => (None, Notice::Current(build)),
			UpdateEvent::Failed { why, version } => {
				self.failed_target = version;
				(Some(Status::Failed(why.clone())), Notice::Failed(why))
			},
		};
		self.engine = None;
		self.status = status;
		self.notice = Some(notice);
	}
}

/// Work shared by desktop windows. Host ids are local to each window.
#[derive(Default)]
struct Shared {
	runs:  RefCell<HashMap<String, Run>>,
	wakes: Arc<Mutex<Vec<Weak<Wake>>>>,
}

impl Shared {
	fn wake(&self) {
		wake_windows(&self.wakes);
	}

	fn worker_wake(&self) -> Wake {
		let wakes = Arc::clone(&self.wakes);
		Wake::new(move || wake_windows(&wakes))
	}
}

fn wake_windows(wakes: &Mutex<Vec<Weak<Wake>>>) {
	for wake in wakes.lock().iter().filter_map(Weak::upgrade) {
		wake.wake();
	}
}

/// A window's subscription to the shared remote updates.
#[derive(Default)]
pub struct Updates {
	shared: Rc<Shared>,
	wake:   Arc<Wake>,
}

impl Updates {
	fn subscribe(&self) {
		let mut wakes = self.shared.wakes.lock();
		wakes.retain(|wake| wake.strong_count() > 0);
		wakes.push(Arc::downgrade(&self.wake));
	}
}

/// Registers the window for progress and outcomes, even if it starts no update.
pub(in crate::view) fn listen(app: &mut Tern) {
	app.hosts.updates.wake = Arc::new(app.service_wake(Capability::Hosts));
	app.hosts.updates.subscribe();
}

/// A sibling follows the same work, even after the starting window closes.
pub(in crate::view) fn share(owner: &Tern, app: &mut Tern) {
	app.hosts.updates.shared = Rc::clone(&owner.hosts.updates.shared);
	app.hosts.updates.subscribe();
	app.hosts.updates.wake.wake();
}

/// What host `id`'s update shows, if one is under way or ended in a way
/// still worth saying (an install, until the host's link says it runs it).
pub fn status(app: &Tern, id: HostId) -> Option<Status> {
	let host = app.session.host(id)?;
	let runs = app.hosts.updates.shared.runs.borrow();
	let status = runs.get(host.address())?.status.as_ref()?;
	if let Status::Installed(version) = status
		&& !host.service()?.older_than(version)
	{
		return None;
	}
	Some(status.clone())
}

/// Whether a window requested an update directly or got the host's preference.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
	Manual,
	Automatic,
}

fn candidate(
	app: &Tern,
	host: &Host,
	service: &Service,
	release: Option<&str>,
	request: Request,
) -> Option<Upgrade> {
	if host.link.state != HostState::Connected {
		return None;
	}
	let upgrade = service.upgrade(release)?;
	if request == Request::Automatic && (release.is_none() || upgrade.command().is_some()) {
		return None;
	}
	if let Some(run) = app.hosts.updates.shared.runs.borrow().get(host.address()) {
		if request == Request::Automatic && run.source_commit == service.commit {
			return None;
		}
		match &run.status {
			Some(Status::Running(_)) => return None,
			Some(Status::Installed(version)) if service.older_than(version) => return None,
			_ => {},
		}
	}
	Some(upgrade)
}

/// How host `id` is updated now: it is connected, runs an older Tern (any
/// Tern, to a development build), and no update of it is under way or
/// waiting on its service to start again.
pub fn offered(app: &Tern, id: HostId) -> Option<Upgrade> {
	let host = app.session.host(id)?;
	candidate(app, host, &host.service()?, crate::release(), Request::Manual)
}

/// Whether some host is offered an update (the palette lists Update remote
/// host… then).
pub fn any(app: &Tern) -> bool {
	app.session
		.hosts()
		.iter()
		.any(|h| offered(app, h.id).is_some())
}

/// Updates host `id` unasked, as its own Update automatically setting says.
///
/// `auto_update` is each machine's own: a host without a window of its own
/// updates when a window reaches it, when it runs an older Tern whose
/// service updates over the link. Otherwise its Update button stays the
/// way (a service from before it updated over the link takes a tab there).
/// A development build, which can't tell an older Tern from a newer one,
/// updates no host unasked.
pub fn auto(app: &mut Tern, id: HostId) {
	start_requested(app, id, Request::Automatic);
}

/// Updates host `id` the way its service takes it: over the link, else in
/// a tab there running `tern remote update`.
pub fn start(app: &mut Tern, id: HostId) {
	start_requested(app, id, Request::Manual);
}

fn start_requested(app: &mut Tern, id: HostId, request: Request) {
	let Some(host) = app.session.host(id) else {
		return;
	};
	let Some(service) = host.service() else {
		return;
	};
	let Some(upgrade) = candidate(app, host, &service, crate::release(), request) else {
		return;
	};
	if let Some(command) = upgrade.command() {
		tracing::info!(host = id, command, "remote host update opened in a tab there");
		super::super::prefs::close(app);
		app.session.open_on(id, command.to_owned());
		app.render();
		super::super::stage::focus_grid(app);
		return;
	}
	let Some(spec) = app.session.host_spec(id) else {
		return;
	};
	if request == Request::Automatic {
		tracing::info!(host = id, "remote host updates itself: updating it");
	}
	let updates = &app.hosts.updates;
	let (engine, status) =
		match HostUpdate::start(spec, service.target, updates.shared.worker_wake()) {
			Ok(engine) => (
				Some(engine),
				Status::Running(tr!("blocks.hosts.finding_the_newest_build").into_owned()),
			),
			Err(error) => {
				tracing::warn!(error = %error, "cannot start remote host update");
				(None, Status::Failed(error.to_string()))
			},
		};
	updates
		.shared
		.runs
		.borrow_mut()
		.insert(host.address().to_owned(), Run {
			engine,
			status: Some(status),
			source_commit: service.commit,
			failed_target: None,
			requester: Arc::downgrade(&updates.wake),
			notice: None,
		});
	updates.shared.wake();
}

/// Retires a failure when any window reconnects to the requested or a newer
/// version.
pub(in crate::view) fn reconcile(app: &Tern) {
	let shared = &app.hosts.updates.shared;
	let mut runs = shared.runs.borrow_mut();
	let release = crate::release();
	let mut cleared = false;
	for (address, run) in &mut *runs {
		if matches!(run.status, Some(Status::Failed(_)))
			&& let Some(version) = run.failed_target.as_deref().or(release)
			&& app.session.hosts().iter().any(|host| {
				host.address() == address
					&& host.link.state == HostState::Connected
					&& host
						.service()
						.is_some_and(|service| !service.older_than(version))
			}) {
			run.status = None;
			run.notice = None;
			cleared = true;
		}
	}
	drop(runs);
	if cleared {
		shared.wake();
	}
}

/// Takes the shared updates' news; a completion toast goes only to its
/// requester.
pub fn poll(app: &mut Tern) {
	let updates = &app.hosts.updates;
	for run in updates.shared.runs.borrow_mut().values_mut() {
		if let Some(engine) = &run.engine {
			for event in engine.poll() {
				run.apply(event);
			}
		}
	}
	reconcile(app);
	let requester = Arc::downgrade(&updates.wake);
	let mut runs = updates.shared.runs.borrow_mut();
	for (address, run) in &mut *runs {
		if !requester.ptr_eq(&run.requester) {
			continue;
		}
		let Some(event) = run.notice.take() else {
			continue;
		};
		let name = app
			.session
			.hosts()
			.iter()
			.find(|host| host.address() == address)
			.map_or(address.as_str(), |host| &host.name);
		match event {
			Notice::Installed(build) => {
				stencil_kit::toast(
					&mut app.ui,
					&tr!(
						"blocks.hosts.updated_name_to_tern_build",
						name = stencil_i18n::Arg::display(&name),
						build = stencil_i18n::Arg::display(&build)
					),
					&tr!("blocks.hosts.its_service_starts_again_as_the_new_build_your"),
				);
			},
			Notice::Current(build) => {
				stencil_kit::toast(
					&mut app.ui,
					&tr!("blocks.hosts.name_is_up_to_date", name = stencil_i18n::Arg::display(&name)),
					&tr!(
						"blocks.hosts.it_runs_tern_build_the_newest_build",
						build = stencil_i18n::Arg::display(&build)
					),
				);
			},
			Notice::Failed(why) => {
				stencil_kit::toast_level(
					&mut app.ui,
					ToastLevel::Error,
					&tr!("blocks.hosts.could_not_update_name", name = stencil_i18n::Arg::display(&name)),
					&why,
				);
			},
		}
	}
}

/// The row's line while the host downloads `build`.
fn downloading(build: &str, downloaded: u64, size: u64) -> String {
	if downloaded == 0 || size == 0 {
		return tr!(
			"blocks.hosts.downloading_tern_build_there",
			build = stencil_i18n::Arg::display(&build)
		);
	}
	#[expect(clippy::cast_precision_loss, reason = "sizes in MB for people")]
	let (done, total) = (downloaded as f64 / 1e6, size as f64 / 1e6);
	tr!(
		"blocks.hosts.downloading_tern_build_there_done_of_total_mb",
		build = stencil_i18n::Arg::display(&build),
		done = format!("{done:.1}"),
		total = format!("{total:.1}")
	)
}

/// What the row says under the host's name for `status`.
pub fn describe(status: &Status) -> String {
	match status {
		Status::Running(note) => note.clone(),
		Status::Installed(version) => {
			tr!(
				"blocks.hosts.installed_tern_version_its_service_is_starting_again",
				version = stencil_i18n::Arg::display(&version)
			)
		},
		Status::Failed(why) => {
			tr!("blocks.hosts.update_failed_why", why = stencil_i18n::Arg::display(&why))
		},
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{session::Session, settings::Settings, view::prefs};

	fn window() -> Tern {
		Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true))
	}

	fn service(version: &str) -> Service {
		Service {
			version: version.into(),
			commit: format!("build-{version}"),
			updates: true,
			..Service::default()
		}
	}

	fn connect(app: &mut Tern, address: &str) -> HostId {
		let id = app.session.stage_host(address).expect("host");
		app.session.set_host_state(id, HostState::Connected);
		app.session.set_host_service(id, service("1.0.1"));
		id
	}

	fn stage_run(app: &Tern, id: HostId) {
		let host = app.session.host(id).expect("host");
		let updates = &app.hosts.updates;
		updates
			.shared
			.runs
			.borrow_mut()
			.insert(host.address().into(), Run {
				engine:        None,
				status:        Some(Status::Running("Starting update".into())),
				source_commit: host.service().expect("service").commit,
				failed_target: None,
				requester:     Arc::downgrade(&updates.wake),
				notice:        None,
			});
	}

	fn fail(app: &Tern, address: &str) {
		app.hosts
			.updates
			.shared
			.runs
			.borrow_mut()
			.get_mut(address)
			.expect("an update")
			.apply(UpdateEvent::Failed {
				why:     "connection lost".into(),
				version: Some("1.0.3".into()),
			});
	}

	#[test]
	fn automatic_updates_share_the_remote_address_across_windows_not_the_slot() {
		let mut first = window();
		let mut second = window();
		share(&first, &mut second);
		let first_id = connect(&mut first, "remote.example");
		let other_id = connect(&mut second, "other.example");
		let second_id = connect(&mut second, "remote.example");
		stage_run(&first, first_id);
		drop(first);

		let offer = |id, request| {
			let host = second.session.host(id).expect("host");
			candidate(&second, host, &host.service().expect("service"), Some("1.0.2"), request)
		};
		assert_eq!(offer(second_id, Request::Automatic), None);
		assert_eq!(offer(second_id, Request::Manual), None);
		assert_eq!(offer(other_id, Request::Automatic), Some(Upgrade::Link));

		// A second window arriving after a quick failure must not launch its
		// own automatic retry; Update is still available for an explicit retry.
		fail(&second, "remote.example");
		assert_eq!(offer(second_id, Request::Automatic), None);
		assert_eq!(offer(second_id, Request::Manual), Some(Upgrade::Link));
	}

	#[test]
	fn an_update_failure_clears_after_reconnecting_to_the_requested_version() {
		let mut app = window();
		let id = connect(&mut app, "remote.example");
		stage_run(&app, id);
		fail(&app, "remote.example");
		app.session.set_host_service(id, service("1.0.2"));
		app.poll();
		assert!(matches!(status(&app, id), Some(Status::Failed(_))));
		prefs::open(&mut app, Some(prefs::Page::Hosts));
		app.render();
		let shows_failure = |app: &Tern| {
			app.ui
				.query_all(".tn-ph .s")
				.unwrap()
				.into_iter()
				.any(|line| app.ui.text_content(line).contains("connection lost"))
		};
		assert!(shows_failure(&app));

		app.session.set_host_service(id, service("1.0.3"));
		app.poll();
		assert_eq!(status(&app, id), None);
		assert!(!shows_failure(&app));

		app.session.set_host_service(id, service("1.0.2"));
		app.poll();
		assert_eq!(status(&app, id), None, "the previous failure is gone, not hidden");
	}
}
