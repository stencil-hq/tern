//! Pane recordings, uploaded to live.omp.sh as clips.
//!
//! Record pane (the palette, a terminal's pane menu) has the pane's daemon
//! write what its program writes into an `.ompcast` v2 clip
//! ([`crate::daemon::wire::Request::Record`]); stopping it uploads it, which
//! every control that stops one says ([`stop_label`]). Discard recording
//! ([`discard`]) throws it away instead, once asked.
//!
//! While a pane is recorded, its edge glows red (stage.css
//! `.tn-pane.recording`, over the agent glow; dimmed and still while paused)
//! and a glass pill floats in its top-right corner in every window showing
//! it ([`Pill`]): a pulsing dot, the length (`m:ss`, ticked by a timer on the
//! document clock, [`tick`]), Pause or Resume, Discard and Stop. A recording
//! that reached the clip's limits says so and waits to be stopped.
//!
//! Recording needs a Stencil account: signed out, Record pane starts
//! signing in and says why. The clip comes back to the window that stopped
//! it (or started it, when the pane ended it): a worker posts it to
//! `{TERN_LIVE_URL or https://live.omp.sh}/api/clips` with the account's
//! token while the pill reads Uploading, then the clip's link goes on the
//! clipboard and a toast offers to open it. A clip that can't go up is
//! saved under Tern's state directory (`recordings/`), and the toast names
//! the file.

use std::{borrow::Cow, time::Duration};

use stencil_hash::HashMap;
use stencil_i18n::tr;
use stencil_kit::ToastLevel;
use stencil_ui::{Document, NodeId, TimerId, ui};
use stencil_window::system::{DialogResult, MessageBox, MessageKind};
use tern_icons::Icon;

use super::Tern;
#[cfg(desktop)]
use super::services::Capability;
use crate::{
	daemon::{
		client::{Client, NoClip, Recorded, Recording},
		wire::{self, RecordAction, RecordPhase},
	},
	session::{
		Session,
		hosts::{self, host_of, native},
	},
};

/// The live clip service when `TERN_LIVE_URL` names none.
#[cfg(desktop)]
const DEFAULT_LIVE_URL: &str = "https://live.omp.sh";
/// Overrides the live clip service's origin (a local one for tests).
#[cfg(desktop)]
const LIVE_URL_ENV: &str = "TERN_LIVE_URL";
/// How long an upload may take, headers and body (30 MiB on a slow link).
#[cfg(desktop)]
const UPLOAD_TIMEOUT: Duration = Duration::from_mins(5);
/// How long the account worker may take for a token.
#[cfg(desktop)]
const TOKEN_WAIT: Duration = Duration::from_secs(30);

/// What this window does with recordings: the clips it uploads.
#[derive(Default)]
pub struct Recorder {
	/// Panes whose clip this window is uploading (their pill reads
	/// Uploading).
	uploading: Vec<u64>,
	/// Where each pane's recording stood when the window last rendered:
	/// news that changes it renders again ([`poll`]).
	seen:      HashMap<u64, RecordPhase>,
	/// The recordings ([`Recording::take`]) the user throws away
	/// ([`discard`]).
	discards:  HashMap<u64, Discard>,
	/// The uploads under way.
	#[cfg(desktop)]
	uploads:   Vec<flume::Receiver<Uploaded>>,
}

/// Where throwing a pane's recording away stands.
enum Discard {
	/// The question is open, with the clips that came meanwhile and may be
	/// of the recording (its program exited): they wait for the answer.
	Asking(Vec<Recorded>),
	/// Confirmed: a clip already on its way here is dropped.
	Confirmed,
	/// As [`Discard::Confirmed`], and the user heard that it could not be
	/// done.
	Undone,
}

#[cfg(desktop)]
pub(in crate::view) fn install(app: &mut Tern) {
	app.subscribe(app.stage.root(), &[Capability::Recordings], poll_uploads);
}

/// What the pill shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
	/// Recording: the dot pulses and the time runs.
	Recording,
	/// Paused: the dot and time stand.
	Paused,
	/// The clip is full: it waits to be stopped.
	Full,
	/// The clip is on its way up.
	Uploading,
}

#[derive(Clone)]
struct PillAction(u64, RecordAction);

/// A pane's floating recording control (`.tn-rec`).
pub struct Pill {
	/// Where the control and its timer live.
	host:  NodeId,
	timer: Option<TimerId>,
}

impl Pill {
	/// An empty control in `body`.
	pub fn mount(ui: &mut Document, body: NodeId) -> Self {
		let host = ui!(retain ui, body => <div class="tn-rec-host"/>);
		ui.on_action::<PillAction>(host, |doc, action| {
			let PillAction(id, action) = action.clone();
			super::defer(doc, move |app| match action {
				RecordAction::Discard => discard(app, id),
				action => {
					let take = recording(&app.session, id).map_or(0, |r| r.take);
					act(app, id, take, action);
				},
			});
			true
		});
		Self { host, timer: None }
	}

	/// Shows `look` for pane `id`, its recording at `elapsed`.
	///
	/// `uploads`: stopping it uploads the clip ([`uploads`]).
	fn show(
		&mut self,
		ui: &mut Document,
		id: u64,
		look: Option<Look>,
		elapsed: Duration,
		uploads: bool,
	) {
		ui!(patch ui, self.host =>
			<div class="tn-rec-host">
				if let Some(look) = look {
					<div class="tn-rec" role="toolbar" aria-label={tr!("stage.record.recording")}
						class:on={look == Look::Recording} class:paused={look == Look::Paused}
						class:full={look == Look::Full} class:uploading={look == Look::Uploading}
						on:pointerdown={|_, ev| ev.stop()}>
						<span class="tn-rec-dot" aria-hidden="true"/>
						if look != Look::Uploading {
							<span class="tn-rec-time" role="timer">{clock(elapsed)}</span>
						}
						<span class="tn-rec-note">{match look {
							Look::Recording => std::borrow::Cow::Borrowed(""),
							Look::Paused => tr!("stage.record.paused"),
							Look::Full => tr!("stage.record.limit_reached"),
							Look::Uploading => tr!("stage.record.uploading"),
						}}</span>
						if look == Look::Recording {
							<button class="tn-rec-btn" type="button" title={tr!("stage.record.pause_recording")}
								aria-label={tr!("stage.record.pause_recording")}
								on:click={PillAction(id, RecordAction::Pause)}><i:pause/></button>
						} else if look == Look::Paused {
							<button class="tn-rec-btn" type="button" title={tr!("stage.record.resume_recording")}
								aria-label={tr!("stage.record.resume_recording")}
								on:click={PillAction(id, RecordAction::Resume)}><i:play/></button>
						}
						if look != Look::Uploading {
							<button class="tn-rec-btn" type="button" title={tr!("stage.record.discard_recording")}
								aria-label={tr!("stage.record.discard_recording")}
								on:click={PillAction(id, RecordAction::Discard)}><i:trash/></button>
							<button class="tn-rec-btn tn-rec-stop" type="button" title={stop_label(uploads)}
								aria-label={stop_label(uploads)}
								on:click={PillAction(id, RecordAction::Stop)}><i:stop/></button>
						}
					</div>
				}
			</div>
		);
		if look != Some(Look::Recording) {
			if let Some(timer) = self.timer.take() {
				ui.cancel_timer_for(self.host, timer);
			}
		} else if self.timer.is_none() {
			let into = u64::try_from(elapsed.as_millis() % 1000).unwrap_or(0);
			// Just past the second, so it reads the new one.
			let wait = (1000 - into + 5) as f64;
			self.timer = Some(
				ui.after_for(self.host, wait, move |doc| super::defer(doc, move |app| tick(app, id))),
			);
		}
	}
}

/// `elapsed` as `m:ss` (`h:mm:ss` past an hour).
pub(super) fn clock(elapsed: Duration) -> String {
	let secs = elapsed.as_secs();
	let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
	if h > 0 {
		format!("{h}:{m:02}:{s:02}")
	} else {
		format!("{m}:{s:02}")
	}
}

/// The daemon client of pane `id`'s host.
fn client(session: &Session, id: u64) -> Option<&Client> {
	session.screen_client(host_of(id))
}

/// Pane `id`'s recording as its daemon last said; `None` while it is not
/// recorded.
pub fn recording(session: &Session, id: u64) -> Option<Recording> {
	client(session, id)?.recording(native(id))
}

/// What pane `id`'s recording `take` goes by now ([`Client::recording_now`]).
fn now(session: &Session, id: u64, take: u64) -> u64 {
	client(session, id).map_or(take, |client| client.recording_now(native(id), take))
}

/// Whether pane `id` can be recorded: it runs a program, on a host whose
/// daemon records panes.
fn recordable(session: &Session, id: u64) -> bool {
	session.pane(id).is_some_and(|p| p.term.is_some())
		&& client(session, id).is_some_and(|c| c.level() >= wire::RECORD_LEVEL)
}

/// Whether a clip that comes back to this window goes up: it is signed in.
/// Elsewhere (signed out, a phone, a browser tab) stopping uploads nothing.
pub const fn uploads(app: &Tern) -> bool {
	cfg!(desktop) && super::account::signed_in(app)
}

/// What stopping a recording is called; `uploads` as [`uploads`] says.
fn stop_label(uploads: bool) -> Cow<'static, str> {
	if uploads {
		tr!("stage.record.stop_recording_and_upload")
	} else {
		tr!("stage.record.stop_recording")
	}
}

/// What stopping a recording from window `app` is called.
pub fn stop_label_in(app: &Tern) -> Cow<'static, str> {
	stop_label(uploads(app))
}

/// Whether the pane menu offers Record pane or stopping the recording for
/// pane `id`.
pub fn offered(app: &Tern, id: u64) -> bool {
	recording(&app.session, id).is_some() || (cfg!(native) && recordable(&app.session, id))
}

/// Whether Record pane runs for the focused pane (the palette lists it).
pub fn available(app: &Tern) -> bool {
	app.session.focus_id().is_some_and(|id| offered(app, id))
}

/// Whether the focused pane is recorded: Record pane reads as stopping it,
/// and the palette lists Discard recording.
pub fn focused_recording(app: &Tern) -> bool {
	app.session
		.focus_id()
		.is_some_and(|id| recording(&app.session, id).is_some())
}

/// Record pane on the focused pane ([`toggle`]).
pub fn toggle_focused(app: &mut Tern) {
	if let Some(id) = app.session.focus_id() {
		toggle(app, id);
	}
}

/// Starts recording pane `id`, or stops recording it.
pub fn toggle(app: &mut Tern, id: u64) {
	if let Some(Recording { take, .. }) = recording(&app.session, id) {
		act(app, id, take, RecordAction::Stop);
	} else {
		start(app, id);
	}
}

/// [`discard`] on the focused pane.
pub fn discard_focused(app: &mut Tern) {
	if let Some(id) = app.session.focus_id() {
		discard(app, id);
	}
}

/// Asks whether to throw pane `id`'s recording away, then does: nothing is
/// uploaded or saved.
///
/// It asks once: a question open for it stays the only one, also when the
/// link dropped and the daemon says that it is the same recording, and a
/// confirmed discard is not asked about again.
pub fn discard(app: &mut Tern, id: u64) {
	let Some(Recording { take, .. }) = recording(&app.session, id) else {
		return;
	};
	let mut discards = app.recorder.discards.iter();
	let asked = discards.any(|(&of, state)| {
		let open = matches!(state, Discard::Asking(_));
		of == take || (open && now(&app.session, id, of) == take)
	});
	if asked {
		return;
	}
	app.recorder
		.discards
		.insert(take, Discard::Asking(Vec::new()));
	let question = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(tr!("stage.record.discard_recording_question").into_owned()),
		message:  tr!("stage.record.discard_recording_detail").into_owned(),
		detail:   None,
		buttons:  vec![
			tr!("stage.record.discard_recording").into_owned(),
			tr!("stage.ask.cancel").into_owned(),
		],
		default:  1,
		cancel:   Some(1),
		checkbox: None,
	};
	super::ask::message_box_then(app, question, move |app: &mut Tern, result| {
		let confirmed = matches!(result, DialogResult::Message { button: 0, .. });
		discard_answered(app, id, take, confirmed);
	});
	app.render();
}

/// Throws pane `id`'s recording `take` away when `confirmed`, else leaves it
/// as it is: one that ended while the question was open goes up as it would
/// have. A later recording of the pane is left alone.
fn discard_answered(app: &mut Tern, id: u64, take: u64, confirmed: bool) {
	let Some(Discard::Asking(clips)) = app.recorder.discards.remove(&take) else {
		return;
	};
	if confirmed {
		app.recorder.discards.insert(take, Discard::Confirmed);
		// A clip that may be of a later one too shows that this one is over.
		let over = clips
			.iter()
			.any(|clip| clip.over || clip.takes.last() != Some(&take));
		if !over {
			end_discarded(app, id, take);
		}
	}
	for clip in clips {
		finished(app, id, clip);
	}
	app.render();
}

/// Has pane `id`'s daemon throw recording `take` away while it runs, or says
/// why that can't be done.
fn end_discarded(app: &mut Tern, id: u64, take: u64) {
	// The link may have dropped and come back while the question was open.
	let current = now(&app.session, id, take);
	if recording(&app.session, id).is_some_and(|r| r.take == current) {
		app.recorder.discards.insert(current, Discard::Confirmed);
		act(app, id, current, RecordAction::Discard);
		return;
	}
	let why = match client(&app.session, id) {
		Some(client) if client.recording_over(native(id), current) => {
			if client.level() >= wire::RECORD_ID_LEVEL {
				// Its daemon says when the clip went to another window.
				return;
			}
			tr!("stage.record.its_clip_may_have_gone_to_another_window")
		},
		// The link dropped while the question was open, and the daemon has not
		// said that it still had this one when the link came back.
		Some(_) => tr!("stage.record.the_connection_to_its_host_was_interrupted"),
		None => tr!("stage.record.its_host_is_not_connected"),
	};
	undone(app, &[take], &why);
}

/// Says once why those of `takes` that the user threw away could not be.
fn undone(app: &mut Tern, takes: &[u64], why: &str) {
	let mut news = false;
	for take in takes {
		if let Some(discard @ Discard::Confirmed) = app.recorder.discards.get_mut(take) {
			*discard = Discard::Undone;
			news = true;
		}
	}
	if news {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("stage.record.couldn_t_discard_the_recording"),
			why,
		);
	}
}

/// Starts recording pane `id`, titled as the pane: signed out, signs in
/// first.
fn start(app: &mut Tern, id: u64) {
	if !super::account::signed_in(app) {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Info,
			&tr!("stage.record.sign_in_to_record_panes"),
			&tr!("stage.record.recordings_upload_to_live_omp_sh_with"),
		);
		super::account::sign_in(app);
		return;
	}
	let Some(title) = app.session.pane(id).map(crate::session::Pane::label) else {
		return;
	};
	act(app, id, 0, RecordAction::Start { title });
}

/// Asks pane `id`'s daemon to do `action` to its recording `take`
/// ([`Recording::take`]; starting one, any).
fn act(app: &mut Tern, id: u64, take: u64, action: RecordAction) {
	let discards = &app.recorder.discards;
	let asking = |take| matches!(discards.get(&take), Some(Discard::Asking(_)));
	let sent =
		client(&app.session, id).map(|client| client.record(native(id), take, action, asking));
	match sent {
		Some(Ok(())) => {},
		Some(Err(error)) => {
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Error,
				&tr!("stage.record.can_t_record_this_pane"),
				&error.to_string(),
			);
		},
		None => {
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Error,
				&tr!("stage.record.can_t_record_this_pane"),
				&tr!("stage.record.its_host_is_not_connected"),
			);
		},
	}
	app.render();
}

/// Shows pane `id`'s recording on its pane (`root`'s classes, the glow) and
/// in its control.
pub(super) fn sync_pane(
	ui: &mut Document,
	root: NodeId,
	pill: &mut Pill,
	id: u64,
	session: &Session,
	recorder: &Recorder,
	uploads: bool,
) {
	let state = recording(session, id);
	let look = match state.map(|r| r.phase) {
		Some(RecordPhase::Recording) => Some(Look::Recording),
		Some(RecordPhase::Paused) => Some(Look::Paused),
		Some(RecordPhase::Full) => Some(Look::Full),
		None => recorder.uploading.contains(&id).then_some(Look::Uploading),
	};
	ui.toggle_class(root, "recording", state.is_some());
	ui.toggle_class(root, "rec-still", matches!(look, Some(Look::Paused | Look::Full)));
	ui.toggle_class(root, "rec-shown", look.is_some());
	pill.show(ui, id, look, state.map_or_default(|r| r.elapsed), uploads);
}

/// The time on pane `id`'s control is due a new second.
fn tick(app: &mut Tern, id: u64) {
	let state = recording(&app.session, id);
	let uploads = uploads(app);
	let Tern { ui, stage, .. } = app;
	let Some(pill) = stage.record_pill(id) else {
		return;
	};
	pill.timer = None;
	// Other phases render when the session reports the transition.
	if let Some(r) = state.filter(|r| r.phase == RecordPhase::Recording) {
		pill.show(ui, id, Some(Look::Recording), r.elapsed, uploads);
	}
}

/// Takes what the daemons said of recordings: clips that came back to this
/// window go up; true when a recording's state changed, so the window
/// renders.
pub fn poll(app: &mut Tern) -> bool {
	let mut ended = Vec::new();
	for host in app.session.hosts() {
		if let Some(client) = host.link.client() {
			ended.extend(
				client
					.take_recorded()
					.into_iter()
					.map(|r| (hosts::tagged(host.id, r.pane), r)),
			);
		}
	}
	let mut changed = !ended.is_empty();
	for (id, recorded) in ended {
		finished(app, id, recorded);
	}
	let now: HashMap<u64, RecordPhase> = app
		.session
		.panes
		.iter()
		.filter_map(|p| Some((p.id, recording(&app.session, p.id)?.phase)))
		.collect();
	if now != app.recorder.seen {
		app.recorder.seen = now;
		changed = true;
	}
	changed
}

/// A recording of pane `id` ended with its clip, or why there is none. A clip
/// that may be of one asked about waits for the answer ([`discard_answered`]),
/// unless it may also be of one thrown away; so does the news that it went to
/// another window.
fn finished(app: &mut Tern, id: u64, recorded: Recorded) {
	let discards = &mut app.recorder.discards;
	let known = recorded.takes.len();
	let thrown = recorded
		.takes
		.iter()
		.filter(|take| matches!(discards.get(take), Some(Discard::Confirmed | Discard::Undone)))
		.count();
	if thrown == 0 && !matches!(recorded.cast, Err(NoClip::Failed(_))) {
		let asked = recorded
			.takes
			.iter()
			.copied()
			.find(|take| discards.contains_key(take));
		if let Some(Discard::Asking(clips)) = asked.and_then(|take| discards.get_mut(&take)) {
			clips.push(recorded);
			return;
		}
	}
	match recorded.cast {
		Ok(_) if thrown > 0 && (recorded.same || thrown == known) => {},
		Ok(cast) if known > 0 && thrown == 0 => {
			tracing::info!(pane = id, bytes = cast.len(), "pane recording to upload");
			upload(app, id, cast);
		},
		Ok(cast) => {
			tracing::warn!(pane = id, "a clip may be of a discarded recording");
			unsure(app, &cast);
		},
		Err(NoClip::Elsewhere) => {
			undone(app, &recorded.takes, &tr!("stage.record.its_clip_went_to_another_window"));
		},
		Err(NoClip::Undiscarded) => {
			let why = tr!("stage.record.its_clip_may_have_gone_to_another_window");
			undone(app, &recorded.takes, &why);
		},
		Err(NoClip::Failed(error)) => {
			tracing::warn!(pane = id, %error, "pane recording failed");
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Error,
				&tr!("stage.record.recording_failed"),
				&error,
			);
		},
	}
}

/// Clip `cast` may be of a recording thrown away or of one the user wants: it
/// doesn't go up, but is saved, and a toast says where. A browser tab keeps no
/// files.
fn unsure(app: &mut Tern, cast: &[u8]) {
	let why = tr!("stage.record.clip_not_uploaded_detail");
	#[cfg(native)]
	let why = kept(&why, &save(cast));
	#[cfg(wasm)]
	let _ = cast;
	stencil_kit::toast_level(
		&mut app.ui,
		ToastLevel::Error,
		&tr!("stage.record.clip_not_uploaded"),
		&why,
	);
}

/// `error`, and where the clip was `saved` or why it wasn't.
#[cfg(native)]
fn kept(error: &str, saved: &Result<std::path::PathBuf, String>) -> String {
	match saved {
		Ok(path) => tr!(
			"stage.record.saved_to",
			error = stencil_i18n::Arg::display(&error),
			path_display = stencil_i18n::Arg::display(&(path.display())),
		),
		Err(why) => tr!(
			"stage.record.not_saved",
			error = stencil_i18n::Arg::display(&error),
			why = stencil_i18n::Arg::display(&why),
		),
	}
}

/// How a clip went: its link, or why it didn't go up and where it was
/// saved (or why it wasn't).
#[cfg(native)]
type Clip = Result<String, (String, Result<std::path::PathBuf, String>)>;

/// What an upload came to.
#[cfg(desktop)]
struct Uploaded {
	/// The pane recorded.
	pane: u64,
	/// How it went.
	clip: Clip,
}

/// How the worker gets the account's token.
#[cfg(desktop)]
enum Bearer {
	/// From the account worker.
	Access(crate::account::Access),
	/// A scenario's signed-in account (`account signed-in`): no worker, so
	/// a stand-in token, for a local clip service.
	Scripted,
}

#[cfg(desktop)]
impl Bearer {
	/// A fresh token.
	fn token(&self) -> Result<String, String> {
		match self {
			Self::Access(access) => access.token(TOKEN_WAIT),
			Self::Scripted => Ok(String::from("scripted")),
		}
	}
}

/// Posts pane `id`'s clip `cast` to the live clip service on a worker;
/// [`poll_uploads`] takes the outcome.
#[cfg(desktop)]
fn upload(app: &mut Tern, id: u64, cast: bytes::Bytes) {
	let bearer = if uploads(app) {
		super::account::access(app)
			.map(Bearer::Access)
			.or_else(|| super::account::scripted_in(app).then_some(Bearer::Scripted))
	} else {
		None
	};
	let Some(bearer) = bearer else {
		failed_upload(
			app,
			id,
			&cast,
			tr!("stage.record.sign_in_to_stencil_to_upload_recordings").into_owned(),
		);
		return;
	};
	let (tx, rx) = flume::bounded(1);
	let wake = app.service_wake(Capability::Recordings);
	let worker = cast.clone();
	let spawned = stencil_thread::Builder::new("tern-clip-upload", stencil_thread::Qos::Utility)
		.spawn(move || {
			let _span = tracing::debug_span!("clip_upload", bytes = worker.len()).entered();
			let clip = post(&bearer, &worker).map_err(|error| {
				tracing::warn!(%error, "cannot upload a recording");
				let saved = save(&worker);
				(error, saved)
			});
			if tx.send(Uploaded { pane: id, clip }).is_ok() {
				wake.wake();
			}
		});
	match spawned {
		Ok(_) => {
			app.recorder.uploads.push(rx);
			app.recorder.uploading.push(id);
		},
		Err(error) => failed_upload(app, id, &cast, error.to_string()),
	}
}

/// A clip that can't go up from this window: saved, and a toast says
/// where.
#[cfg(native)]
fn failed_upload(app: &mut Tern, id: u64, cast: &[u8], error: String) {
	let saved = save(cast);
	report(app, id, Err((error, saved)));
}

/// A window that can't upload (no account here): the clip is saved, and a
/// toast says where.
#[cfg(all(native, not(desktop)))]
fn upload(app: &mut Tern, id: u64, cast: bytes::Bytes) {
	failed_upload(
		app,
		id,
		&cast,
		tr!("stage.record.uploading_recordings_needs_tern_for_the_desktop").into_owned(),
	);
}

/// A browser tab keeps no files: the clip is dropped, and a toast says so.
#[cfg(wasm)]
fn upload(app: &mut Tern, _id: u64, _cast: bytes::Bytes) {
	stencil_kit::toast_level(
		&mut app.ui,
		ToastLevel::Error,
		&tr!("stage.record.couldn_t_keep_the_recording"),
		&tr!("stage.record.stop_recordings_in_tern_for_the_desktop"),
	);
}

/// The live clip service's origin.
#[cfg(desktop)]
fn live_url() -> String {
	std::env::var(LIVE_URL_ENV)
		.ok()
		.map(|v| v.trim().trim_end_matches('/').to_owned())
		.filter(|v| !v.is_empty())
		.unwrap_or_else(|| DEFAULT_LIVE_URL.to_owned())
}

/// Posts gzipped clip `cast` (`POST /api/clips`): its link, or the
/// service's error.
#[cfg(desktop)]
fn post(bearer: &Bearer, cast: &[u8]) -> Result<String, String> {
	let token = bearer.token()?;
	let origin = live_url();
	let mut response = crate::account::http_agent(Some(UPLOAD_TIMEOUT))
		.post(format!("{origin}/api/clips"))
		.header("Authorization", &format!("Bearer {token}"))
		.header("Content-Type", stencil_filetype::mime::APPLICATION_X_NDJSON)
		.header("Content-Encoding", "gzip")
		.header("Accept", stencil_filetype::mime::APPLICATION_JSON)
		.send(cast)
		.map_err(|e| {
			tr!(
				"stage.record.could_not_reach",
				origin = AsRef::<str>::as_ref(&origin),
				e = stencil_i18n::Arg::display(&e),
			)
		})?;
	let status = response.status().as_u16();
	let body = response.body_mut().read_to_vec().map_err(|e| {
		tr!(
			"stage.record.could_not_read_the_answer_from",
			origin = AsRef::<str>::as_ref(&origin),
			e = stencil_i18n::Arg::display(&e),
		)
	})?;
	answer(status, &body)
}

/// The clip's link from the service's answer `body` of `status`, else its
/// error.
#[cfg(desktop)]
fn answer(status: u16, body: &[u8]) -> Result<String, String> {
	let json: Option<serde_json::Value> = serde_json::from_slice(body).ok();
	let field = |key: &str| {
		json
			.as_ref()
			.and_then(|j| j.get(key))
			.and_then(serde_json::Value::as_str)
			.map(str::to_owned)
	};
	if (200..300).contains(&status) {
		return field("url")
			.filter(|url| url.starts_with("https://") || url.starts_with("http://"))
			.ok_or_else(|| tr!("stage.record.the_clip_service_gave_no_link").into_owned());
	}
	Err(
		field("error")
			.unwrap_or_else(|| tr!("stage.record.the_clip_service_answered", status = status,)),
	)
}

/// Saves clip `cast` under the state directory's `recordings/`: its path.
#[cfg(native)]
fn save(cast: &[u8]) -> Result<std::path::PathBuf, String> {
	let dir = crate::daemon::state_dir()
		.ok_or_else(|| tr!("stage.record.tern_has_no_state_directory").into_owned())?
		.join("recordings");
	std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
	let stamp = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S");
	let mut path = dir.join(format!("Tern-{stamp}.ompcast.gz"));
	let mut n = 1;
	while path.exists() {
		n += 1;
		path = dir.join(format!("tern-{stamp}-{n}.ompcast.gz"));
	}
	std::fs::write(&path, cast).map_err(|e| e.to_string())?;
	Ok(path)
}

/// Takes the uploads that finished: the link goes on the clipboard, and a
/// toast offers to open it or says what went wrong.
#[cfg(desktop)]
fn poll_uploads(app: &mut Tern) {
	let mut done = Vec::new();
	app.recorder.uploads.retain(|rx| match rx.try_recv() {
		Ok(uploaded) => {
			done.push(uploaded);
			false
		},
		Err(flume::TryRecvError::Empty) => true,
		Err(flume::TryRecvError::Disconnected) => false,
	});
	if done.is_empty() {
		return;
	}
	for uploaded in done {
		report(app, uploaded.pane, uploaded.clip);
	}
	app.render();
}

/// Says how pane `id`'s clip went: its link copied, or the error and where
/// it was saved.
#[cfg(native)]
fn report(app: &mut Tern, id: u64, clip: Clip) {
	app.recorder.uploading.retain(|&pane| pane != id);
	match clip {
		Ok(url) => {
			tracing::info!(pane = id, %url, "recording uploaded");
			app.system.set_clipboard(stencil_window::ClipboardData {
				text: Some(url.clone()),
				..stencil_window::ClipboardData::default()
			});
			let open = url.clone();
			stencil_kit::toast_action(
				&mut app.ui,
				ToastLevel::Success,
				&tr!("stage.record.clip_uploaded"),
				&tr!("stage.record.link_copied", url = AsRef::<str>::as_ref(&url)),
				&tr!("stage.record.open"),
				"",
				move |doc| {
					let open = open.clone();
					super::defer(doc, move |app| app.system.open_url(open));
				},
			);
		},
		Err((error, saved)) => {
			let sub = kept(&error, &saved);
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Error,
				&tr!("stage.record.couldn_t_upload_the_clip"),
				&sub,
			);
		},
	}
}

#[cfg(all(test, desktop))]
mod tests {
	use std::sync::Arc;

	use parking_lot::Mutex;

	use super::{super::commands::Command, *};
	use crate::daemon::{
		client::{self, Welcome},
		identity::Identity,
		wire::{Reply, Request},
	};

	#[test]
	fn the_clock_reads_minutes_and_seconds_then_hours() {
		assert_eq!(clock(Duration::from_millis(999)), "0:00");
		assert_eq!(clock(Duration::from_secs(75)), "1:15");
		assert_eq!(clock(Duration::from_secs(3_725)), "1:02:05");
	}

	#[test]
	fn the_service_answer_gives_the_link_or_its_error() {
		let created = br#"{"id":"AbCdEf12","url":"https://live.omp.sh/c/AbCdEf12"}"#;
		assert_eq!(answer(201, created), Ok(String::from("https://live.omp.sh/c/AbCdEf12")));
		assert_eq!(
			answer(413, br#"{"error":"clip too large"}"#),
			Err(String::from("clip too large"))
		);
		assert_eq!(answer(503, b"busy"), Err(String::from("The clip service answered 503")));
		assert!(answer(201, br#"{"url":"javascript:alert(1)"}"#).is_err(), "only web links");
	}

	/// A window whose focused pane is recorded on its daemon, the daemon's
	/// client, what the window asks of it and the pane.
	fn recorded() -> (Tern, Client, Arc<Mutex<Vec<Request>>>, u64) {
		recorded_at(wire::VERSION)
	}

	/// As [`recorded`], on a daemon at level `level`.
	fn recorded_at(level: u32) -> (Tern, Client, Arc<Mutex<Vec<Request>>>, u64) {
		let (mut app, client, sent, id) = unrecorded_at(level);
		runs(&client, id, 1);
		poll(&mut app);
		app.render();
		(app, client, sent, id)
	}

	/// As [`recorded`], its pane not recorded.
	fn unrecorded() -> (Tern, Client, Arc<Mutex<Vec<Request>>>, u64) {
		unrecorded_at(wire::VERSION)
	}

	/// What a daemon that keeps no structure says as the window joins.
	fn welcome() -> Welcome {
		Welcome {
			ids:      1,
			layout:   None,
			identity: Identity::local(),
			conn:     1,
			build:    None,
			version:  wire::VERSION,
			plugins:  None,
			window:   Some(String::new()),
		}
	}

	/// How a window reaches a daemon again whose link dropped.
	#[derive(Clone, Copy, Debug, PartialEq, Eq)]
	enum Back {
		/// Its client reconnects by itself, as a network link's does.
		Same,
		/// Another client takes its place, as this machine's daemon's and a
		/// browser tab's does, and hears of the recordings once it has.
		New,
		/// As [`Back::New`], which heard of them before.
		Told,
	}

	impl Back {
		const ALL: [Self; 3] = [Self::Same, Self::New, Self::Told];
	}

	/// The ways of [`Back`], and links that drop twice.
	const DROPS: [&[Back]; 6] = [
		&[Back::Same],
		&[Back::New],
		&[Back::Told],
		&[Back::Same, Back::Same],
		&[Back::New, Back::New],
		&[Back::Told, Back::Told],
	];

	/// The link of `client` drops and is `back`, recording `number` of pane
	/// `id` still running: the client it is back through and what the window
	/// asks of it.
	fn reconnect(
		app: &mut Tern,
		(client, sent): (&Client, &Arc<Mutex<Vec<Request>>>),
		back: Back,
		id: u64,
		number: u64,
	) -> (Client, Arc<Mutex<Vec<Request>>>) {
		client.drop_link();
		if back == Back::Same {
			runs_on(client, id, number);
			return (client.clone(), Arc::clone(sent));
		}
		let (next, sent) = client::recording(client.level(), None);
		if back == Back::Told {
			runs_on(&next, id, number);
		}
		app.session.rejoin(next.clone(), welcome());
		if back == Back::New {
			runs_on(&next, id, number);
		}
		(next, sent)
	}

	/// As [`unrecorded`], on a daemon at level `level`.
	fn unrecorded_at(level: u32) -> (Tern, Client, Arc<Mutex<Vec<Request>>>, u64) {
		let settings = crate::settings::Settings::default();
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		let (client, sent) = client::recording(level, None);
		app.session.attach(client.clone(), welcome());
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let id = app.session.focus_id().expect("a pane");
		app.session.pane_mut(id).expect("the pane").term = Some(stencil_term::Terminal::remote(
			stencil_term::Screen::with_config(80, 24, stencil_term::Config::default()),
			crate::session::tests::Played,
			&stencil_term::Inbox::new(),
		));
		app.render();
		(app, client, sent, id)
	}

	fn sign_in(app: &mut Tern) {
		let script = super::super::account::Script::SignedIn { name: None, picture: None };
		assert!(script.run(app).is_ok());
	}

	/// The names of the recording control's buttons, each its tooltip too.
	fn pill_names(app: &Tern) -> Vec<String> {
		let buttons = app.ui.query_all(".tn-rec-btn").expect("selector");
		let attr = |node, name| {
			let value = app.ui.attr(node, name).and_then(|v| v.text());
			value.expect("a name").into_owned()
		};
		buttons
			.into_iter()
			.map(|node| {
				assert_eq!(attr(node, "title"), attr(node, "aria-label"));
				attr(node, "aria-label")
			})
			.collect()
	}

	/// The rows of pane `id`'s menu.
	fn menu_rows(app: &mut Tern, id: u64) -> Vec<String> {
		let menu = stencil_termview::GridMenu { x: 100.0, y: 100.0, ..Default::default() };
		super::super::menus::pane_menu(app, id, menu);
		app.ui.update(2000.0);
		let rows = app.ui.query_all(".pop .mi").expect("selector");
		let rows = rows.into_iter().map(|r| app.ui.text_content(r)).collect();
		super::super::menus::close(app);
		rows
	}

	/// The palette's commands that act on a recording, as it names them.
	fn commands(app: &Tern) -> Vec<String> {
		Command::ALL
			.into_iter()
			.filter(|c| matches!(c.id(), "record_pane" | "discard_recording") && c.available(app))
			.map(|c| c.label_in(app).into_owned())
			.collect()
	}

	/// Presses the recording control's button `name`.
	fn press(app: &mut Tern, name: &str) {
		let at = pill_names(app).iter().position(|n| n == name);
		let at = at.unwrap_or_else(|| panic!("no {name} button"));
		let button = app.ui.query_all(".tn-rec-btn").expect("selector")[at];
		app.ui.click(button);
		app.drain_deferred();
	}

	/// Answers the one open question with `button`.
	fn answer_question(app: &mut Tern, button: usize) {
		let [question] = app.system.dialogs().collect::<Vec<_>>()[..] else {
			panic!("one question is open");
		};
		let result = DialogResult::Message { button, checked: false };
		stencil_window::system::answer_dialog(app, question, result);
	}

	/// What the window asked of the recording since the last call.
	fn asked(sent: &Mutex<Vec<Request>>) -> Vec<RecordAction> {
		std::mem::take(&mut *sent.lock())
			.into_iter()
			.filter_map(|request| match request {
				Request::Record { action, .. } => Some(action),
				_ => None,
			})
			.collect()
	}

	/// A daemon that does not say which recording a clip is of.
	const OLD: u32 = 98;

	/// The daemon says that recording `number` of pane `id` runs.
	fn runs(client: &Client, id: u64, number: u64) {
		let recording = if client.level() > OLD { number } else { 0 };
		let state = wire::RecordState { recording, phase: RecordPhase::Recording, elapsed_ms: 0 };
		client.hear(Reply::Recording { pane: native(id), state: Some(state), elsewhere: 0 });
	}

	/// The link is back, recording `number` of pane `id` still running.
	fn runs_on(client: &Client, id: u64, number: u64) {
		let recording = if client.level() > OLD { number } else { 0 };
		let state = wire::RecordState { recording, phase: RecordPhase::Recording, elapsed_ms: 5000 };
		client.hear(Reply::Recording { pane: native(id), state: Some(state), elsewhere: 0 });
	}

	/// The clip `body` of recording `number` of pane `id` comes.
	fn clip(client: &Client, id: u64, number: u64, body: &'static [u8]) {
		let recording = if client.level() > OLD { number } else { 0 };
		let cast = bytes::Bytes::from_static(body);
		client.hear(Reply::Recorded { pane: native(id), recording, cast, error: None });
	}

	/// The daemon says that pane `id` is not recorded any more.
	fn over(client: &Client, id: u64) {
		client.hear(Reply::Recording { pane: native(id), state: None, elsewhere: 0 });
	}

	/// The daemon says why recording `number` of pane `id` gave no clip.
	fn no_clip(client: &Client, id: u64, number: u64, error: &str) {
		let recording = if client.level() > OLD { number } else { 0 };
		let (cast, error) = (bytes::Bytes::new(), Some(error.to_owned()));
		client.hear(Reply::Recorded { pane: native(id), recording, cast, error });
	}

	/// The clips saved under the state directory `dir`.
	fn saved(dir: &std::path::Path) -> Vec<Vec<u8>> {
		std::fs::read_dir(dir.join("recordings")).map_or_default(|files| {
			files
				.map(|f| std::fs::read(f.expect("a file").path()).expect("a clip"))
				.collect()
		})
	}

	/// The first recording of pane `id` ends and its clip comes back.
	fn clip_arrives(app: &mut Tern, client: &Client, id: u64) {
		over(client, id);
		clip(client, id, 1, b"clip");
		poll(app);
		app.render();
	}

	/// What the toasts shown say.
	fn toasts(app: &Tern) -> Vec<String> {
		let toasts = app.ui.query_all(".toast").expect("selector");
		toasts.into_iter().map(|t| app.ui.text_content(t)).collect()
	}

	/// How often the user was told that a clip did not go up.
	fn told(app: &Tern) -> usize {
		let toasts = toasts(app);
		toasts
			.iter()
			.filter(|t| t.contains("A clip was not uploaded"))
			.count()
	}

	/// Presses Discard recording and confirms.
	fn throw_away(app: &mut Tern) {
		app.render();
		press(app, "Discard recording");
		answer_question(app, 0);
	}

	/// Waits for the one clip that goes up: its body.
	fn sent_up(app: &Tern, service: &flume::Receiver<(String, Vec<u8>)>) -> Vec<u8> {
		assert_eq!(app.recorder.uploads.len(), 1, "one clip goes up");
		let wait = Duration::from_secs(10);
		service.recv_timeout(wait).expect("the clip goes up").1
	}

	/// Points the clip service and the state directory at local ones.
	fn local_service(dir: &std::path::Path) -> std::net::TcpListener {
		let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
		let origin = format!("http://{}", listener.local_addr().expect("address"));
		// SAFETY: nextest runs each test in a process of its own; nothing
		// else reads the environment here.
		unsafe {
			std::env::set_var(LIVE_URL_ENV, origin);
			std::env::set_var(crate::settings::CONFIG_DIR_ENV, dir);
		}
		listener
	}

	/// Takes one clip on `listener`: its request line and body.
	fn serve_one(listener: std::net::TcpListener) -> flume::Receiver<(String, Vec<u8>)> {
		use std::io::{BufRead as _, Read as _, Write as _};
		let (tx, rx) = flume::bounded(1);
		stencil_thread::Builder::new("test-clip-service", stencil_thread::Qos::Utility)
			.spawn(move || {
				let (stream, _) = listener.accept().expect("an upload");
				let mut reader = std::io::BufReader::new(stream);
				let mut request = String::new();
				reader.read_line(&mut request).expect("a request line");
				let mut length = 0;
				loop {
					let mut line = String::new();
					reader.read_line(&mut line).expect("a header");
					if line.trim().is_empty() {
						break;
					}
					let line = line.to_ascii_lowercase();
					if let Some(n) = line.strip_prefix("content-length:") {
						length = n.trim().parse().expect("a length");
					}
				}
				let mut body = vec![0; length];
				reader.read_exact(&mut body).expect("the clip");
				let answer = r#"{"url":"https://clips.example/c/1"}"#;
				write!(
					reader.get_mut(),
					"HTTP/1.1 201 Created\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
					answer.len()
				)
				.expect("answered");
				let _ = tx.send((request, body));
			})
			.expect("the service");
		rx
	}

	/// A phone has no sign-in: Record pane is offered there as anywhere, but
	/// stopping a recording promises no upload.
	#[test]
	fn a_window_that_cannot_sign_in_promises_no_upload() {
		let phone = |app: &mut Tern| {
			assert!(super::super::phone::Script::Phone(None).run(app).is_ok());
		};
		let (mut app, _client, _sent, id) = unrecorded();
		let menu = menu_rows(&mut app, id);
		phone(&mut app);
		assert!(menu.iter().any(|n| n.contains("Record")), "{menu:?}");
		assert_eq!(commands(&app), ["Record pane"]);

		let (mut app, _client, _sent, id) = recorded();
		let menu = menu_rows(&mut app, id);
		phone(&mut app);
		for names in [menu, pill_names(&app), commands(&app)] {
			assert!(names.iter().any(|n| n == "Stop recording"), "{names:?}");
			assert!(names.iter().any(|n| n == "Discard recording"), "{names:?}");
			assert!(!names.iter().any(|n| n.contains("upload")), "{names:?}");
		}
	}

	#[test]
	fn stop_uploads_the_clip() {
		let dir = tempfile::tempdir().expect("tmp");
		let service = serve_one(local_service(dir.path()));
		let (mut app, client, sent, id) = recorded();
		sign_in(&mut app);
		asked(&sent);
		press(&mut app, "Stop recording and upload");
		assert_eq!(asked(&sent), [RecordAction::Stop]);
		clip_arrives(&mut app, &client, id);
		let wait = Duration::from_secs(10);
		let (request, body) = service.recv_timeout(wait).expect("the clip goes up");
		assert!(request.starts_with("POST /api/clips "), "{request}");
		assert_eq!(body, b"clip");
		let uploaded = app.recorder.uploads[0]
			.recv_timeout(wait)
			.expect("the outcome");
		assert_eq!(uploaded.clip, Ok(String::from("https://clips.example/c/1")));
	}

	/// Discard asks the daemon to throw the recording away, and a clip that
	/// was already on its way (the program exited) goes nowhere either,
	/// whether it comes before the answer or after.
	#[test]
	fn discard_uploads_and_saves_nothing() {
		for clip_first in [false, true] {
			let dir = tempfile::tempdir().expect("tmp");
			let service = local_service(dir.path());
			service.set_nonblocking(true).expect("nonblocking");
			let (mut app, client, sent, id) = recorded();
			sign_in(&mut app);
			asked(&sent);
			press(&mut app, "Discard recording");
			assert_eq!(asked(&sent), [], "it asks first");
			if clip_first {
				clip_arrives(&mut app, &client, id);
				answer_question(&mut app, 0);
			} else {
				answer_question(&mut app, 0);
				assert_eq!(asked(&sent), [RecordAction::Discard]);
				clip_arrives(&mut app, &client, id);
			}
			assert!(app.recorder.uploads.is_empty() && app.recorder.uploading.is_empty());
			assert!(service.accept().is_err(), "nothing reached the clip service");
			assert!(!dir.path().join("recordings").exists(), "nothing was saved");
		}
	}

	#[test]
	fn canceling_a_discard_keeps_the_recording_and_a_clip_that_came_meanwhile() {
		let dir = tempfile::tempdir().expect("tmp");
		let service = serve_one(local_service(dir.path()));
		let (mut app, client, sent, id) = recorded();
		sign_in(&mut app);
		asked(&sent);
		press(&mut app, "Discard recording");
		answer_question(&mut app, 1);
		assert_eq!(asked(&sent), []);
		assert!(recording(&app.session, id).is_some());

		press(&mut app, "Discard recording");
		clip_arrives(&mut app, &client, id);
		assert!(app.recorder.uploads.is_empty(), "it waits for the answer");
		answer_question(&mut app, 1);
		let (_, body) = service
			.recv_timeout(Duration::from_secs(10))
			.expect("the clip goes up");
		assert_eq!(body, b"clip");
	}

	/// Stop and then Discard are pressed on a stalled link, which drops with
	/// the question open: the clip that Stop asked for waits for the answer.
	#[test]
	fn a_clip_asked_for_before_the_link_dropped_waits_for_the_open_question() {
		for level in [wire::VERSION, OLD] {
			for discarded in [false, true] {
				let dir = tempfile::tempdir().expect("tmp");
				let service = serve_one(local_service(dir.path()));
				let (mut app, client, _sent, id) = recorded_at(level);
				sign_in(&mut app);
				toggle(&mut app, id);
				press(&mut app, "Discard recording");
				client.drop_link();
				runs_on(&client, id, 1);
				over(&client, id);
				clip(&client, id, 1, b"clip");
				poll(&mut app);
				assert!(app.recorder.uploads.is_empty(), "level {level}: it waits");
				assert_eq!(toasts(&app), [""; 0], "level {level}: nothing is decided yet");
				if discarded {
					answer_question(&mut app, 0);
					assert!(app.recorder.uploads.is_empty(), "level {level}");
					assert_eq!(saved(dir.path()).len(), usize::from(level == OLD), "level {level}");
					let unsure = usize::from(level == OLD);
					assert_eq!((told(&app), toasts(&app).len()), (unsure, unsure), "level {level}");
				} else {
					answer_question(&mut app, 1);
					assert_eq!(sent_up(&app, &service), b"clip", "level {level}");
					assert_eq!(told(&app), 0);
				}
			}
		}
	}

	/// The link drops with the question open, and the recording that came back
	/// is stopped before the answer: its clip waits all the same.
	#[test]
	fn stopping_after_the_link_dropped_does_not_answer_the_open_question() {
		for (level, back) in [wire::VERSION, OLD]
			.into_iter()
			.flat_map(|level| Back::ALL.map(|back| (level, back)))
		{
			for discarded in [false, true] {
				let dir = tempfile::tempdir().expect("tmp");
				let service = serve_one(local_service(dir.path()));
				let (mut app, client, sent, id) = recorded_at(level);
				sign_in(&mut app);
				press(&mut app, "Discard recording");
				let (client, sent) = reconnect(&mut app, (&client, &sent), back, id, 1);
				asked(&sent);
				toggle(&mut app, id);
				assert_eq!(asked(&sent), [RecordAction::Stop], "level {level}, {back:?}");
				over(&client, id);
				clip(&client, id, 1, b"clip");
				poll(&mut app);
				assert!(app.recorder.uploads.is_empty(), "level {level}, {back:?}: it waits");
				answer_question(&mut app, usize::from(!discarded));
				if discarded {
					assert!(app.recorder.uploads.is_empty(), "level {level}, {back:?}");
					assert_eq!(told(&app), usize::from(level == OLD), "level {level}, {back:?}");
				} else {
					assert_eq!(sent_up(&app, &service), b"clip", "level {level}, {back:?}");
					assert_eq!(told(&app), 0);
				}
			}
		}
	}

	/// The clip of a stopped recording comes from a daemon that does not say
	/// whose it is, with the question about the next one open: it waits too,
	/// beside the clip of that one, which a confirmed discard still ends.
	#[test]
	fn every_clip_that_may_be_of_the_recording_asked_about_waits() {
		for discarded in [false, true] {
			let dir = tempfile::tempdir().expect("tmp");
			let listener = local_service(dir.path());
			let services = [listener.try_clone().expect("a second listener"), listener].map(serve_one);
			let (mut app, client, sent, id) = recorded_at(OLD);
			sign_in(&mut app);
			toggle(&mut app, id);
			over(&client, id);
			toggle(&mut app, id);
			runs(&client, id, 2);
			app.render();
			press(&mut app, "Discard recording");
			asked(&sent);
			clip(&client, id, 1, b"first");
			poll(&mut app);
			assert!(app.recorder.uploads.is_empty(), "it waits for the answer");
			assert_eq!(told(&app), 0);
			if discarded {
				answer_question(&mut app, 0);
				assert_eq!(asked(&sent), [RecordAction::Stop], "the one that runs is ended");
				assert_eq!(told(&app), 1, "the first was wanted");
			}
			over(&client, id);
			clip(&client, id, 2, b"second");
			poll(&mut app);
			assert!(app.recorder.uploads.is_empty());
			if discarded {
				assert_eq!(told(&app), 1, "the discarded one is not news");
			} else {
				answer_question(&mut app, 1);
				let wait = Duration::from_secs(10);
				let mut bodies = services.map(|s| s.recv_timeout(wait).expect("both go up").1);
				bodies.sort();
				assert_eq!(bodies, [&b"first"[..], b"second"]);
				assert_eq!(told(&app), 0);
			}
		}
	}

	/// The clip waits as its host's link drops: the recording is known to be
	/// over, so a confirmed discard is done, not said to have failed.
	#[test]
	fn a_discard_confirmed_with_the_clip_here_needs_no_link() {
		let (mut app, client, _sent, id) = recorded();
		press(&mut app, "Discard recording");
		over(&client, id);
		clip(&client, id, 1, b"clip");
		client.drop_link();
		poll(&mut app);
		answer_question(&mut app, 0);
		assert!(app.recorder.uploads.is_empty());
		assert_eq!(toasts(&app), [""; 0]);
	}

	/// Another window ended the recording asked about and started its own:
	/// a late answer leaves that one alone.
	#[test]
	fn a_late_answer_does_not_discard_the_recording_that_followed() {
		let (mut app, client, sent, id) = recorded();
		press(&mut app, "Discard recording");
		over(&client, id);
		runs(&client, id, 2);
		asked(&sent);
		answer_question(&mut app, 0);
		assert_eq!(asked(&sent), []);
		assert_eq!(toasts(&app), [""; 0], "the one asked about is over");
	}

	/// The host's link drops while the question is open: with it down, or
	/// back to a daemon that does not say whether the recording there now is
	/// the one asked about, the window says that it was not discarded.
	#[test]
	fn a_discard_confirmed_after_the_link_dropped_says_it_was_not_done() {
		for (level, back) in [(wire::VERSION, false), (OLD, false), (OLD, true)] {
			let (mut app, client, sent, id) = recorded_at(level);
			press(&mut app, "Discard recording");
			client.drop_link();
			if back {
				runs(&client, id, 1);
			}
			asked(&sent);
			answer_question(&mut app, 0);
			assert_eq!(asked(&sent), []);
			let said = toasts(&app);
			assert!(
				matches!(&said[..], [one] if one.contains("Couldn't discard the recording")),
				"level {level}, link back: {back}, {said:?}"
			);
		}
	}

	/// The link drops with the question open and comes back, the daemon's
	/// number saying that the same recording runs: a confirmed discard throws
	/// it away, also once it was stopped, and leaves one that followed alone.
	#[test]
	fn a_discard_confirmed_once_the_recording_is_back_is_done() {
		for drops in DROPS {
			for case in ["it runs", "it is stopping", "it is over", "another runs"] {
				let dir = tempfile::tempdir().expect("tmp");
				let _service = local_service(dir.path());
				let (mut app, mut client, mut sent, id) = recorded();
				sign_in(&mut app);
				press(&mut app, "Discard recording");
				for &back in drops {
					(client, sent) = reconnect(&mut app, (&client, &sent), back, id, 1);
				}
				if case != "it runs" {
					toggle(&mut app, id);
				}
				let ended = matches!(case, "it is over" | "another runs");
				if ended {
					over(&client, id);
				}
				if case == "another runs" {
					runs(&client, id, 2);
				}
				asked(&sent);
				answer_question(&mut app, 0);
				let asks = asked(&sent);
				if case == "it runs" {
					assert_eq!(asks, [RecordAction::Discard], "drops {drops:?}");
				} else {
					assert_eq!(asks, [], "drops {drops:?}, {case}");
				}
				if !ended {
					over(&client, id);
				}
				clip(&client, id, 1, b"discarded");
				poll(&mut app);
				assert_eq!(toasts(&app), [""; 0], "drops {drops:?}, {case}");
				assert!(app.recorder.uploads.is_empty(), "drops {drops:?}, {case}");
				assert!(saved(dir.path()).is_empty(), "drops {drops:?}, {case}");
				let recorded = recording(&app.session, id).is_some();
				assert_eq!(recorded, case == "another runs", "drops {drops:?}, {case}");
			}
		}
	}

	/// The link drops with the question open and comes back: Discard, pressed
	/// again on the same recording, opens no second question.
	#[test]
	fn a_recording_that_is_back_is_not_asked_about_twice() {
		for back in Back::ALL {
			let (mut app, client, sent, id) = recorded();
			press(&mut app, "Discard recording");
			reconnect(&mut app, (&client, &sent), back, id, 1);
			poll(&mut app);
			app.render();
			press(&mut app, "Discard recording");
			assert_eq!(app.system.dialogs().count(), 1, "{back:?}");
		}
	}

	/// A discard was confirmed and lost with the link, so the recording is
	/// back: Discard asks again, and what the user then says is done.
	#[test]
	fn a_recording_that_outlived_its_discard_can_be_discarded_again() {
		for back in Back::ALL {
			for confirmed in [false, true] {
				let dir = tempfile::tempdir().expect("tmp");
				let service = serve_one(local_service(dir.path()));
				let (mut app, client, sent, id) = recorded();
				sign_in(&mut app);
				throw_away(&mut app);
				let (client, sent) = reconnect(&mut app, (&client, &sent), back, id, 1);
				poll(&mut app);
				app.render();
				asked(&sent);
				press(&mut app, "Discard recording");
				answer_question(&mut app, usize::from(!confirmed));
				if confirmed {
					assert_eq!(asked(&sent), [RecordAction::Discard], "{back:?}");
					continue;
				}
				toggle(&mut app, id);
				assert_eq!(asked(&sent), [RecordAction::Stop], "{back:?}");
				over(&client, id);
				clip(&client, id, 1, b"wanted");
				poll(&mut app);
				assert_eq!(sent_up(&app, &service), b"wanted", "{back:?}");
			}
		}
	}

	/// The program exits while the question is open, the discard is
	/// confirmed, and the next recording is stopped before the clip of the
	/// first comes: that never goes up, the next one's does.
	#[test]
	fn a_discarded_clip_never_goes_up_however_late_it_comes() {
		// The order of the end of 2 (0) and the clips of 1 and 2. Daemons
		// that do not number clips send them in order.
		for (level, order) in [
			(wire::VERSION, [1, 0, 2]),
			(wire::VERSION, [0, 1, 2]),
			(wire::VERSION, [0, 2, 1]),
			(OLD, [1, 0, 2]),
			(OLD, [0, 1, 2]),
			(OLD, [1, 2, 0]),
		] {
			let dir = tempfile::tempdir().expect("tmp");
			let service = serve_one(local_service(dir.path()));
			let (mut app, client, _sent, id) = recorded_at(level);
			sign_in(&mut app);
			press(&mut app, "Discard recording");
			over(&client, id);
			answer_question(&mut app, 0);
			toggle(&mut app, id);
			runs(&client, id, 2);
			toggle(&mut app, id);
			for news in order {
				match news {
					0 => over(&client, id),
					1 => clip(&client, id, 1, b"discarded"),
					_ => clip(&client, id, 2, b"wanted"),
				}
				poll(&mut app);
			}
			assert_eq!(sent_up(&app, &service), b"wanted", "level {level}, {order:?}");
			let kept: &[&[u8]] = if level == OLD { &[b"discarded"] } else { &[] };
			assert_eq!(saved(dir.path()), kept, "level {level}, {order:?}");
		}
	}

	/// The program exits as the discard is on its way, so the daemon still
	/// makes a clip, which comes once the next recording runs.
	#[test]
	fn a_clip_made_as_the_discard_was_on_its_way_does_not_go_up() {
		for level in [wire::VERSION, OLD] {
			let dir = tempfile::tempdir().expect("tmp");
			let _service = local_service(dir.path());
			let (mut app, client, _sent, id) = recorded_at(level);
			sign_in(&mut app);
			throw_away(&mut app);
			over(&client, id);
			toggle(&mut app, id);
			runs(&client, id, 2);
			clip(&client, id, 1, b"discarded");
			poll(&mut app);
			assert!(app.recorder.uploads.is_empty(), "level {level}");
			assert_eq!(saved(dir.path()).len(), usize::from(level == OLD), "level {level}");
			assert_eq!(told(&app), usize::from(level == OLD), "level {level}");
			assert!(recording(&app.session, id).is_some(), "the next one runs on");
		}
	}

	/// A recording is stopped to upload it and the next one thrown away
	/// before its clip comes: it goes up. From a daemon that does not say
	/// whose clip it is, it may be the discarded one's: the user is told.
	#[test]
	fn a_wanted_clip_is_not_lost_silently_to_the_discard_of_the_next_recording() {
		for level in [wire::VERSION, OLD] {
			let dir = tempfile::tempdir().expect("tmp");
			let service = serve_one(local_service(dir.path()));
			let (mut app, client, _sent, id) = recorded_at(level);
			sign_in(&mut app);
			toggle(&mut app, id);
			over(&client, id);
			toggle(&mut app, id);
			runs(&client, id, 2);
			throw_away(&mut app);
			over(&client, id);
			clip(&client, id, 1, b"wanted");
			poll(&mut app);
			if level == OLD {
				assert!(app.recorder.uploads.is_empty());
				assert_eq!(told(&app), 1);
				clip(&client, id, 2, b"discarded");
				poll(&mut app);
				assert!(app.recorder.uploads.is_empty());
				assert_eq!(saved(dir.path()), [b"wanted"], "it is not lost");
				assert_eq!(told(&app), 1, "the discarded one is not news");
			} else {
				assert_eq!(sent_up(&app, &service), b"wanted");
				assert_eq!(told(&app), 0);
			}
		}
	}

	/// With nothing discarded, a clip that comes during the next recording
	/// goes up, whichever daemon sends it.
	#[test]
	fn a_stopped_clip_goes_up_while_the_next_recording_runs() {
		for level in [wire::VERSION, OLD] {
			let dir = tempfile::tempdir().expect("tmp");
			let service = serve_one(local_service(dir.path()));
			let (mut app, client, _sent, id) = recorded_at(level);
			sign_in(&mut app);
			toggle(&mut app, id);
			over(&client, id);
			toggle(&mut app, id);
			runs(&client, id, 2);
			clip(&client, id, 1, b"first");
			poll(&mut app);
			assert_eq!(sent_up(&app, &service), b"first", "level {level}");
			assert!(recording(&app.session, id).is_some(), "the next one runs on");
		}
	}

	/// The program of the recording after a discarded one exits: its clip
	/// goes up, though older daemons may send it before the news of its end.
	#[test]
	fn the_clip_of_a_program_that_exits_after_a_discard_goes_up() {
		for (level, clip_first) in [(wire::VERSION, false), (OLD, false), (OLD, true)] {
			let dir = tempfile::tempdir().expect("tmp");
			let service = serve_one(local_service(dir.path()));
			let (mut app, client, sent, id) = recorded_at(level);
			sign_in(&mut app);
			asked(&sent);
			throw_away(&mut app);
			over(&client, id);
			// One that does not number clips is asked for it, to drop it.
			if asked(&sent) == [RecordAction::Stop] {
				assert_eq!(level, OLD);
				clip(&client, id, 1, b"discarded");
			}
			poll(&mut app);
			assert!(app.recorder.uploads.is_empty(), "the discarded one goes nowhere");
			toggle(&mut app, id);
			runs(&client, id, 2);
			if !clip_first {
				over(&client, id);
			}
			clip(&client, id, 2, b"wanted");
			over(&client, id);
			poll(&mut app);
			assert_eq!(told(&app), 0, "level {level}, clip first: {clip_first}");
			assert_eq!(sent_up(&app, &service), b"wanted");
		}
	}

	/// What is discarded on one pane says nothing of another's clips.
	#[test]
	fn a_discard_on_one_pane_leaves_the_clip_of_another() {
		for level in [wire::VERSION, OLD] {
			let dir = tempfile::tempdir().expect("tmp");
			let service = serve_one(local_service(dir.path()));
			let (mut app, client, _sent, id) = recorded_at(level);
			let other = id + 1000;
			sign_in(&mut app);
			runs(&client, other, 2);
			throw_away(&mut app);
			over(&client, id);
			over(&client, other);
			clip(&client, other, 2, b"wanted");
			clip(&client, id, 1, b"discarded");
			poll(&mut app);
			assert_eq!(sent_up(&app, &service), b"wanted", "level {level}");
			assert_eq!(told(&app), 0);
		}
	}

	/// A recording whose clip never comes here (another window stopped it).
	/// After a wanted one the next clip goes up. After a discarded one it
	/// does too where the daemon numbers them; else it may be the discarded
	/// one's, and the user is told, once.
	#[test]
	fn a_clip_that_never_comes_does_not_hold_up_the_next() {
		for (level, discarded) in
			[(wire::VERSION, false), (wire::VERSION, true), (OLD, false), (OLD, true)]
		{
			let dir = tempfile::tempdir().expect("tmp");
			let service = serve_one(local_service(dir.path()));
			let (mut app, client, _sent, id) = recorded_at(level);
			sign_in(&mut app);
			if discarded {
				press(&mut app, "Discard recording");
			}
			over(&client, id);
			if discarded {
				answer_question(&mut app, 0);
			}
			runs(&client, id, 2);
			toggle(&mut app, id);
			over(&client, id);
			clip(&client, id, 2, b"second");
			poll(&mut app);
			if level == OLD && discarded {
				assert!(app.recorder.uploads.is_empty());
				assert_eq!(told(&app), 1);
				runs(&client, id, 3);
				toggle(&mut app, id);
				over(&client, id);
				clip(&client, id, 3, b"second");
				poll(&mut app);
			}
			assert_eq!(sent_up(&app, &service), b"second", "level {level}");
		}
	}

	/// Another recording starts just as the window asks to discard the one
	/// before: nothing is asked of the new one.
	#[test]
	fn a_request_about_a_recording_that_is_over_is_not_sent() {
		let (app, client, sent, id) = recorded();
		let take = recording(&app.session, id).expect("a recording").take;
		over(&client, id);
		runs(&client, id, 2);
		asked(&sent);
		assert!(
			client
				.record(native(id), take, RecordAction::Discard, |_| false)
				.is_ok()
		);
		assert_eq!(asked(&sent), []);
	}

	/// Stop and then Discard are pressed on a stalled link, which drops:
	/// whether or not they reach the next connection, the clip that comes
	/// does not go up.
	#[test]
	fn a_clip_asked_for_before_the_link_dropped_does_not_go_up_once_discarded() {
		for level in [wire::VERSION, OLD] {
			for drops in DROPS {
				let dir = tempfile::tempdir().expect("tmp");
				let _service = local_service(dir.path());
				let (mut app, mut client, mut sent, id) = recorded_at(level);
				sign_in(&mut app);
				toggle(&mut app, id);
				throw_away(&mut app);
				for &back in drops {
					(client, sent) = reconnect(&mut app, (&client, &sent), back, id, 1);
				}
				over(&client, id);
				clip(&client, id, 1, b"discarded");
				poll(&mut app);
				assert!(app.recorder.uploads.is_empty(), "level {level}, drops {drops:?}");
				let unsure = usize::from(level == OLD);
				assert_eq!(
					(told(&app), saved(dir.path()).len()),
					(unsure, unsure),
					"level {level}, drops {drops:?}"
				);
			}
		}
	}

	/// What is wanted still goes up after a link dropped: a clip asked for
	/// before it, a recording that a lost discard left running and that is
	/// then stopped, and the one after a discarded one. That one may be the
	/// discarded one where the daemon does not number them: it is saved.
	#[test]
	fn a_wanted_clip_goes_up_after_the_link_dropped() {
		for (level, back) in [wire::VERSION, OLD]
			.into_iter()
			.flat_map(|level| Back::ALL.map(|back| (level, back)))
		{
			for case in ["asked for before", "stopped after all", "the next one"] {
				let dir = tempfile::tempdir().expect("tmp");
				let service = serve_one(local_service(dir.path()));
				let (mut app, client, sent, id) = recorded_at(level);
				sign_in(&mut app);
				if case == "asked for before" {
					toggle(&mut app, id);
				} else {
					throw_away(&mut app);
				}
				let number = if case == "the next one" { 2 } else { 1 };
				let (client, _sent) = reconnect(&mut app, (&client, &sent), back, id, number);
				if case == "stopped after all" {
					toggle(&mut app, id);
				}
				over(&client, id);
				clip(&client, id, number, b"wanted");
				poll(&mut app);
				if level == OLD && case == "the next one" {
					assert!(app.recorder.uploads.is_empty(), "{back:?}");
					assert_eq!(told(&app), 1, "{back:?}");
					assert_eq!(saved(dir.path()), [b"wanted"], "{back:?}");
					continue;
				}
				assert_eq!(told(&app), 0, "level {level}, {back:?}, {case}");
				assert_eq!(sent_up(&app, &service), b"wanted", "level {level}, {back:?}, {case}");
			}
		}
	}

	/// Discard is pressed again before the daemon answers the first: that
	/// one stands, with nothing left to cancel.
	#[test]
	fn a_confirmed_discard_is_not_asked_about_again() {
		for level in [wire::VERSION, OLD] {
			let dir = tempfile::tempdir().expect("tmp");
			let _service = local_service(dir.path());
			let (mut app, client, _sent, id) = recorded_at(level);
			sign_in(&mut app);
			throw_away(&mut app);
			press(&mut app, "Discard recording");
			assert_eq!(app.system.dialogs().count(), 0, "level {level}");
			clip_arrives(&mut app, &client, id);
			assert!(app.recorder.uploads.is_empty(), "level {level}");
		}
	}

	/// An older daemon's clip may come before the news that its recording
	/// ended: as it goes up, Discard is not offered for it any more.
	#[test]
	fn a_clip_going_up_cannot_be_discarded() {
		let dir = tempfile::tempdir().expect("tmp");
		let service = serve_one(local_service(dir.path()));
		let (mut app, client, _sent, id) = recorded_at(OLD);
		sign_in(&mut app);
		toggle(&mut app, id);
		clip(&client, id, 1, b"clip");
		poll(&mut app);
		app.render();
		assert!(!commands(&app).iter().any(|n| n == "Discard recording"));
		assert_eq!(pill_names(&app), [""; 0], "it reads Uploading");
		assert_eq!(sent_up(&app, &service), b"clip");
	}

	/// Stop and then Discard are pressed on a stalled link, which comes back:
	/// the daemon ends the recording once and says of any further request
	/// that nothing is recorded. The clip goes nowhere, and nothing failed.
	#[test]
	fn a_discard_after_a_waiting_stop_is_no_failure() {
		for level in [wire::VERSION, OLD] {
			let dir = tempfile::tempdir().expect("tmp");
			let _service = local_service(dir.path());
			let (mut app, client, sent, id) = recorded_at(level);
			sign_in(&mut app);
			asked(&sent);
			toggle(&mut app, id);
			throw_away(&mut app);
			let requests = asked(&sent);
			assert_eq!(requests.first(), Some(&RecordAction::Stop));
			over(&client, id);
			for request in &requests[1..] {
				if *request == RecordAction::Stop {
					no_clip(&client, id, 1, "the pane is not recorded");
				}
			}
			clip(&client, id, 1, b"discarded");
			poll(&mut app);
			assert_eq!(toasts(&app), [""; 0], "level {level}");
			assert!(app.recorder.uploads.is_empty(), "level {level}");
			assert!(saved(dir.path()).is_empty(), "level {level}");
		}
	}

	/// What goes wrong with a recording is still said, also right after a
	/// discard.
	#[test]
	fn a_real_failure_is_still_said() {
		for level in [wire::VERSION, OLD] {
			for (discards, error) in
				[(false, "the pane is not recorded"), (true, "the daemon's recorder stopped")]
			{
				let (mut app, client, _sent, id) = recorded_at(level);
				if discards {
					throw_away(&mut app);
					over(&client, id);
					runs(&client, id, 2);
				}
				toggle(&mut app, id);
				over(&client, id);
				no_clip(&client, id, if discards { 2 } else { 1 }, error);
				poll(&mut app);
				let said = toasts(&app);
				assert!(
					matches!(&said[..], [one] if one.contains("Recording failed") && one.contains(error)),
					"level {level}, {said:?}"
				);
			}
		}
	}

	/// The recording is over and its clip did not come here: a daemon that
	/// cannot say where it went leaves the discard in doubt, and so does one
	/// that heard of it too late. The user hears so, once.
	#[test]
	fn a_discard_that_may_not_have_been_done_is_not_said_to_be() {
		let may = "may have gone to another window";
		// Confirmed after the end, and on its way as another window ends it.
		for before_end in [false, true] {
			let (mut app, client, sent, id) = recorded_at(OLD);
			asked(&sent);
			press(&mut app, "Discard recording");
			if before_end {
				answer_question(&mut app, 0);
				assert_eq!(asked(&sent), [RecordAction::Stop]);
				over(&client, id);
				no_clip(&client, id, 1, wire::NOT_RECORDED);
				poll(&mut app);
			} else {
				over(&client, id);
				answer_question(&mut app, 0);
			}
			let said = toasts(&app);
			assert!(matches!(&said[..], [one] if one.contains(may)), "{before_end}, {said:?}");
		}
		// It ended elsewhere while the link was down; the discard arrives.
		let (mut app, client, _sent, id) = recorded();
		throw_away(&mut app);
		client.drop_link();
		no_clip(&client, id, 1, wire::NOT_RECORDED);
		poll(&mut app);
		let said = toasts(&app);
		assert!(matches!(&said[..], [one] if one.contains(may)), "{said:?}");
	}

	/// The link drops with the question open, and another window ends the
	/// recording once it is back, even before this one takes its new client:
	/// a confirmed discard says where the clip went.
	#[test]
	fn a_discard_of_a_recording_that_is_back_says_that_another_window_got_it() {
		for joined in [false, true] {
			let (mut app, client, _sent, id) = recorded();
			press(&mut app, "Discard recording");
			client.drop_link();
			let (client, _sent) = client::recording(wire::VERSION, None);
			if joined {
				app.session.rejoin(client.clone(), welcome());
			}
			runs_on(&client, id, 1);
			client.hear(Reply::Recording { pane: native(id), state: None, elsewhere: 1 });
			if !joined {
				// Another one runs by then.
				runs(&client, id, 2);
				app.session.rejoin(client, welcome());
			}
			poll(&mut app);
			answer_question(&mut app, 0);
			let said = toasts(&app);
			assert!(
				matches!(&said[..], [one] if one.contains("its clip went to another window")),
				"joined first: {joined}, {said:?}"
			);
		}
	}

	/// The discard is on its way as another window gets the clip: the news of
	/// the end and the answer to the discard say so once.
	#[test]
	fn a_discard_overtaken_by_another_window_is_said_once() {
		let (mut app, client, sent, id) = recorded();
		asked(&sent);
		throw_away(&mut app);
		assert_eq!(asked(&sent), [RecordAction::Discard]);
		client.hear(Reply::Recording { pane: native(id), state: None, elsewhere: 1 });
		poll(&mut app);
		no_clip(&client, id, 1, wire::NOT_RECORDED);
		poll(&mut app);
		let said = toasts(&app);
		assert!(
			matches!(&said[..], [one] if one.contains("Couldn't discard the recording")
				&& one.contains("its clip went to another window")),
			"{said:?}"
		);
	}
}
