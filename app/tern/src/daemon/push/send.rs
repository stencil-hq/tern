//! Posting pushes to their gateways, off the daemon's loop.
//!
//! One thread, started with the first push, takes messages from a queue
//! and posts each with the grant's secret: a notification to
//! `POST {gateway}/v1/grants/{grant}/notify`, a state of the phone's live
//! surface to `POST {gateway}/v1/grants/{grant}/activity`. What the gateway
//! answers decides what becomes of it ([`verdict`], [`surface_verdict`]):
//! done, tried again later ([`backoff`], or when a `429`'s `Retry-After`
//! says) until the message is no longer worth delivering, dropped, or the
//! grant itself is forgotten. A newer message about the same notification
//! or the same surface replaces an older one still waiting and takes its
//! turn, so a busy surface cannot cut short a wait the gateway asked for; a
//! failed turn's notification is posted all the same, before it.
//! A grant's surface states also keep to the gateway's budget for them
//! ([`Pace`]): they wait on the host for room rather than draw `429`s.
//! A state goes for no longer than the calls for the user it carries may
//! wait ([`Carried`]), but for those the gateway took with an earlier one:
//! the thread, which posts one message at a time, knows of that before it
//! takes up the next, and before the loop does.
//! Every message's end goes back to the loop ([`Outcome`]), which alone
//! changes the grants. That the gateway took a message says nothing of the
//! phone: no push service tells the host what it delivered.

use std::{
	sync::Arc,
	time::{Duration, Instant},
};

use flume::{Receiver, RecvTimeoutError};
use serde::Serialize;
use stencil_hash::HashMap;
use stencil_thread::{Builder, Qos};

use super::{
	Kind,
	live::{Call, Event},
};

/// How long one post may take, connecting included.
const POST_TIMEOUT: Duration = Duration::from_secs(20);

/// The wait before the first retry, at most.
const FIRST_RETRY: Duration = Duration::from_secs(1);

/// The longest wait between two tries the sender picks by itself.
const LAST_RETRY: Duration = Duration::from_mins(1);

/// How often a grant may post a surface state once its burst is spent: the
/// push gateway's `120 activity posts an hour` per grant.
const SURFACE_EVERY: Duration = Duration::from_secs(30);

/// How many surface states a grant that has been quiet may post at once:
/// the gateway's burst for them.
const SURFACE_BURST: u32 = 20;

/// One push for a gateway.
pub(in crate::daemon) struct Message {
	/// The grant's id.
	pub(super) grant:   String,
	/// Where it is posted.
	pub(super) url:     String,
	/// The grant's secret.
	pub(super) secret:  String,
	/// The id on the phone of the notification or the live surface it is
	/// about.
	pub(super) id:      String,
	/// What it says.
	pub(super) what:    What,
	/// When it is no longer worth delivering.
	pub(super) expires: Instant,
}

impl Message {
	/// Whether it is about the same notification or live surface as `other`.
	fn same(&self, other: &Self) -> bool {
		self.grant == other.grant && self.id == other.id
	}

	/// Whether it is to be posted though `newer` is about the same
	/// notification: a failed turn, whatever its pane did next.
	const fn outlasts(&self, newer: &Self) -> bool {
		matches!(self.what, What::Notify { kind: Kind::Failed, .. })
			&& !matches!(newer.what, What::Notify { kind: Kind::Failed, .. })
	}
}

/// What a message says.
pub(in crate::daemon) enum What {
	/// A notification.
	Notify {
		/// What it is.
		kind:   Kind,
		/// Its sealed text.
		sealed: String,
	},
	/// A state of the grant's live surface.
	Surface {
		/// What it does to the surface.
		event:     Event,
		/// The state's number among the grant's.
		seq:       u64,
		/// The content state, as JSON.
		state:     String,
		/// The calls it carries: whether it lights the screen or alerts again.
		call:      Call,
		/// It is delivered at once, whatever the phone's power saving; one that
		/// was to alert only when it does.
		urgent:    bool,
		/// How many seconds the view shows it before calling itself stale.
		stale_s:   u32,
		/// How many seconds the final state of an [`Event::End`] stays.
		dismiss_s: u32,
		/// The calls for the user it carries that notifications tell when it
		/// does not.
		calls:     Vec<Carried>,
	},
}

/// A call for the user that a live surface's state carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::daemon) struct Carried {
	/// The number of the first state posted with it: once the gateway took
	/// that one or a later one, the call is told.
	pub(in crate::daemon) first: u64,
	/// When a notification tells it instead; `None` when none would.
	pub(in crate::daemon) by:    Option<Instant>,
}

impl Carried {
	/// When notifications tell `calls` at the latest, the gateway having
	/// taken the states up to number `taken`: the earliest time of those
	/// not told yet. `None` without one, and while one is among them that
	/// no notification would tell.
	pub(in crate::daemon) fn end(calls: &[Self], taken: u64) -> Option<Instant> {
		let mut end: Option<Instant> = None;
		for call in calls.iter().filter(|call| call.first > taken) {
			let by = call.by?;
			end = Some(end.map_or(by, |end| end.min(by)));
		}
		end
	}
}

impl Message {
	/// Ends a live surface's state with the calls it carries, the gateway
	/// having taken the states up to number `taken` ([`Carried::end`]).
	fn settle(&mut self, taken: u64) {
		if let What::Surface { calls, .. } = &self.what
			&& let Some(end) = Carried::end(calls, taken)
		{
			self.expires = self.expires.min(end);
		}
	}
}

impl What {
	/// What the message was, for [`Outcome::told`].
	const fn told(&self) -> Told {
		match self {
			Self::Notify { kind, .. } => Told::Notify(*kind),
			Self::Surface { event, seq, .. } => Told::Surface { event: *event, seq: *seq },
		}
	}
}

/// What a message was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::daemon) enum Told {
	/// A notification of the kind.
	Notify(Kind),
	/// A state of the grant's live surface.
	Surface {
		/// What it did to the surface.
		event: Event,
		/// The state's number among the grant's: the answer to the newest
		/// decides how the surface stands.
		seq:   u64,
	},
}

impl Told {
	/// Its name in the logs.
	pub(in crate::daemon) const fn as_str(self) -> &'static str {
		match self {
			Self::Notify(kind) => kind.as_str(),
			Self::Surface { event, .. } => event.as_str(),
		}
	}
}

/// What became of a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::daemon) struct Outcome {
	/// The grant's id.
	pub(in crate::daemon) grant: String,
	/// What the message was.
	pub(in crate::daemon) told:  Told,
	/// How it ended.
	pub(in crate::daemon) end:   End,
}

/// How a message ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::daemon) enum End {
	/// The gateway took it.
	Sent,
	/// The gateway does not know the grant or its secret any more, or the
	/// phone unregistered (the status it answered): the grant is to be
	/// forgotten.
	Forget(u16),
	/// The gateway refuses this message for good (the status it answered).
	Refused(u16),
	/// The gateway did not take it while it was worth delivering.
	Expired,
	/// The gateway has no live surface of the grant to post the state to:
	/// the phone runs none, or has yet to say which.
	Missing,
	/// The phone's live surface is gone for good, the grant is not.
	Gone,
	/// Of an [`Event::End`] only, which is still to be posted and ends once
	/// more: no state before it is posted any more, and what became of each
	/// that was is told. The calls the gateway took none with are the
	/// notifications' to tell, however long the end itself waits.
	Superseded,
}

/// What the gateway's answer means for the message it answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
	/// It is done.
	Sent,
	/// Try again, no sooner than after the given time.
	Retry(Option<Duration>),
	/// Forget the grant.
	Forget,
	/// Drop the message.
	Refuse,
	/// There is no live surface to post to ([`End::Missing`]).
	Missing,
	/// The live surface is gone ([`End::Gone`]).
	Gone,
}

/// What the gateway answering a notification with `status`, with the
/// `Retry-After` header `retry_after` if any, means: `2xx` done; `429` and
/// its own or its push service's failures (`5xx`) worth another try; an
/// unknown or revoked grant, a wrong secret or an unregistered phone
/// (`404`, `401`, `410`) the end of the grant; anything else (`400`,
/// `413`, `422`) the end of the message.
pub(super) fn verdict(status: u16, retry_after: Option<&str>) -> Verdict {
	match status {
		200..=299 => Verdict::Sent,
		429 => Verdict::Retry(
			retry_after
				.and_then(|seconds| seconds.trim().parse::<u64>().ok())
				.map(Duration::from_secs),
		),
		500..=599 => Verdict::Retry(None),
		401 | 404 | 410 => Verdict::Forget,
		_ => Verdict::Refuse,
	}
}

/// What the gateway answering a live surface's state with `status` means:
/// `409` that it has no surface to post to, `410` that the push service
/// knows the surface no more (the phone and its grant stay), anything else
/// what it means for a notification ([`verdict`]).
fn surface_verdict(status: u16, retry_after: Option<&str>) -> Verdict {
	match status {
		409 => Verdict::Missing,
		410 => Verdict::Gone,
		_ => verdict(status, retry_after),
	}
}

/// The wait before retry number `attempt` (from 0): a second, doubling up
/// to a minute, of which `roll` (any number) picks between half and all, so
/// hosts that failed together do not come back together.
pub(super) fn backoff(attempt: u32, roll: u64) -> Duration {
	let whole = FIRST_RETRY
		.saturating_mul(1 << attempt.min(6))
		.min(LAST_RETRY);
	let half = whole / 2;
	let span = u64::try_from(half.as_millis()).unwrap_or(u64::MAX);
	half + Duration::from_millis(roll % (span + 1))
}

/// A random number for [`backoff`] (0 when the system gives none).
pub(super) fn roll() -> u64 {
	let mut bytes = [0; 8];
	let _ = getrandom::fill(&mut bytes);
	u64::from_le_bytes(bytes)
}

/// A message waiting for its next try.
struct Waiting {
	/// The message.
	message: Message,
	/// How many tries failed.
	attempt: u32,
	/// When to try.
	at:      Instant,
}

impl Waiting {
	/// A surface's expiry wakes the sender for fallback without moving the
	/// turn a later replacement inherits.
	fn due(&self) -> Instant {
		match self.message.what {
			What::Notify { .. } => self.at,
			What::Surface { .. } => self.at.min(self.message.expires),
		}
	}
}

/// The messages waiting, oldest first.
#[derive(Default)]
struct Queue(Vec<Waiting>);

impl Queue {
	/// Queues the new `waiting` in place of an older message about the same
	/// notification or the same live surface, which it takes the turn and
	/// the failed tries of: a newer state goes no sooner than the older
	/// one would have, and ends in its own time. A failed turn still waiting
	/// goes before it all the same ([`Message::outlasts`]).
	fn put(&mut self, mut waiting: Waiting) {
		self.0.retain(|older| {
			if !older.message.same(&waiting.message) {
				return true;
			}
			waiting.attempt = waiting.attempt.max(older.attempt);
			waiting.at = waiting.at.max(older.at);
			older.message.outlasts(&waiting.message)
		});
		self.0.push(waiting);
	}

	/// Queues `waiting`, taken before, to be tried again: ahead of a newer
	/// message about the same notification, which goes no sooner.
	fn again(&mut self, waiting: Waiting) {
		let mut before = self.0.len();
		for (at, newer) in self.0.iter_mut().enumerate().rev() {
			if newer.message.same(&waiting.message) {
				newer.at = newer.at.max(waiting.at);
				before = at;
			}
		}
		self.0.insert(before, waiting);
	}

	/// Drops grant `grant`'s messages.
	fn forget(&mut self, grant: &str) {
		self.0.retain(|w| w.message.grant != grant);
	}

	/// When the next try or surface expiry is due; `None` while nothing waits.
	fn next(&self) -> Option<Instant> {
		self.0.iter().map(Waiting::due).min()
	}

	/// Takes the message due at `now` for the longest.
	fn take_due(&mut self, now: Instant) -> Option<Waiting> {
		let (at, due) = self
			.0
			.iter()
			.map(Waiting::due)
			.enumerate()
			.min_by_key(|&(_, due)| due)?;
		(due <= now).then(|| self.0.remove(at))
	}
}

/// Adds `duration` to `base`, saturating at the largest `Instant` the platform
/// can represent rather than panicking or dropping a gateway backoff.
fn saturating_add(base: Instant, duration: Duration) -> Instant {
	if let Some(exact) = base.checked_add(duration) {
		return exact;
	}
	let mut lo = 0_u64;
	let mut hi = duration.as_secs();
	while lo < hi {
		let mid = lo + (hi - lo).div_ceil(2);
		if base.checked_add(Duration::from_secs(mid)).is_some() {
			lo = mid;
		} else {
			hi = mid - 1;
		}
	}
	base.checked_add(Duration::from_secs(lo)).unwrap_or(base)
}

/// Each grant's budget for surface states as the gateway keeps it
/// ([`SURFACE_EVERY`], [`SURFACE_BURST`]), so a busy surface's states wait
/// on the host for room: for each grant, when the posts it made will have
/// been paid for. A post fits while that is at most [`Pace::AHEAD`] away.
#[derive(Default)]
struct Pace(HashMap<String, Instant>);

impl Pace {
	/// How far ahead of now a grant's posts may be paid for: its burst,
	/// less the post being made.
	const AHEAD: Duration = SURFACE_EVERY.saturating_mul(SURFACE_BURST - 1);

	/// The soonest at `now` that grant `grant`'s next surface state fits
	/// its budget.
	fn due(&self, grant: &str, now: Instant) -> Instant {
		self
			.0
			.get(grant)
			.and_then(|&paid| paid.checked_sub(Self::AHEAD))
			.map_or(now, |due| due.max(now))
	}

	/// Charges grant `grant` a post the gateway counted at `now`.
	fn spend(&mut self, grant: &str, now: Instant) {
		match self.0.get_mut(grant) {
			Some(paid) => *paid = saturating_add((*paid).max(now), SURFACE_EVERY),
			None => {
				self
					.0
					.insert(grant.to_owned(), saturating_add(now, SURFACE_EVERY));
			},
		}
	}

	/// The gateway refused grant `grant` a post at `now` for its budget and
	/// admits the next `after` from then: the host's count follows it.
	fn spent(&mut self, grant: &str, now: Instant, after: Duration) {
		let total = after.saturating_add(Self::AHEAD);
		self.0.insert(grant.to_owned(), saturating_add(now, total));
	}

	/// Drops grant `grant`'s budget.
	fn forget(&mut self, grant: &str) {
		self.0.remove(grant);
	}
}

/// The number of the last surface state the gateway took, by grant, but for
/// ends: they carry no call. It says which calls are told: they neither alert
/// again nor end a state ([`Carried::end`]).
#[derive(Default)]
struct Taken(HashMap<String, u64>);

impl Taken {
	/// Grant `grant`'s; 0 before one was.
	fn newest(&self, grant: &str) -> u64 {
		self.0.get(grant).copied().unwrap_or_default()
	}

	/// Whether grant `grant`'s next surface state alerts for `call`.
	fn alerts(&self, grant: &str, call: Call) -> bool {
		match call {
			Call::None | Call::Silent => false,
			Call::Pending { seq } => self.newest(grant) < seq,
			Call::Alert => true,
		}
	}
}

/// What the loop asks of the thread.
enum Job {
	/// Post a message.
	Post(Message),
	/// Drop a grant's waiting messages: the grant went, or its key or
	/// secret changed.
	Forget(String),
}

/// The loop's handle on the posting thread.
pub(in crate::daemon) struct Sender {
	/// Tells the loop what became of each message.
	report: Arc<dyn Fn(Outcome) + Send + Sync>,
	/// The thread's queue, once it started.
	jobs:   Option<flume::Sender<Job>>,
}

impl Sender {
	/// A sender telling `report` (from its thread) what became of each
	/// message.
	pub(in crate::daemon) fn new(report: impl Fn(Outcome) + Send + Sync + 'static) -> Self {
		Self { report: Arc::new(report), jobs: None }
	}

	/// Posts `message` when its turn comes.
	pub(in crate::daemon) fn post(&mut self, message: Message) {
		if let Some(jobs) = self.jobs() {
			let _ = jobs.send(Job::Post(message));
		}
	}

	/// Drops what still waits for grant `grant`.
	pub(in crate::daemon) fn forget(&self, grant: &str) {
		if let Some(jobs) = &self.jobs {
			let _ = jobs.send(Job::Forget(grant.to_owned()));
		}
	}

	/// The thread's queue, starting the thread when it does not run yet;
	/// `None` when it cannot start.
	fn jobs(&mut self) -> Option<&flume::Sender<Job>> {
		if self.jobs.is_none() {
			let (tx, rx) = flume::unbounded();
			let report = Arc::clone(&self.report);
			match Builder::new("tern-daemon-push", Qos::Utility).spawn(move || run(&rx, &*report)) {
				Ok(_) => self.jobs = Some(tx),
				Err(error) => tracing::error!(%error, "cannot start the push sender"),
			}
		}
		self.jobs.as_ref()
	}
}

/// The thread: posts what `jobs` brings until the loop drops its end.
fn run(jobs: &Receiver<Job>, report: &(dyn Fn(Outcome) + Send + Sync)) {
	let agent = crate::account::http_agent(Some(POST_TIMEOUT));
	let mut queue = Queue::default();
	let mut pace = Pace::default();
	let mut taken = Taken::default();
	loop {
		let job = match queue.next() {
			Some(at) => jobs.recv_deadline(at),
			None => jobs.recv().map_err(|_| RecvTimeoutError::Disconnected),
		};
		match job {
			Ok(Job::Post(mut message)) => {
				message.settle(taken.newest(&message.grant));
				let ends = matches!(message.what, What::Surface { event: Event::End, .. }).then(|| {
					let told = message.what.told();
					Outcome { grant: message.grant.clone(), told, end: End::Superseded }
				});
				queue.put(Waiting { message, attempt: 0, at: Instant::now() });
				if let Some(outcome) = ends {
					report(outcome);
				}
				continue;
			},
			Ok(Job::Forget(grant)) => {
				queue.forget(&grant);
				pace.forget(&grant);
				taken.0.remove(&grant);
				continue;
			},
			Err(RecvTimeoutError::Disconnected) => return,
			Err(RecvTimeoutError::Timeout) => {},
		}
		let now = Instant::now();
		let Some(mut waiting) = queue.take_due(now) else {
			continue;
		};
		let (surface, alert) = match waiting.message.what {
			What::Surface { call, .. } => (true, taken.alerts(&waiting.message.grant, call)),
			What::Notify { .. } => (false, false),
		};
		// A surface's state waits for room in its grant's budget: the gateway
		// would refuse it until then. One not worth that wait ends at once.
		let due = if surface {
			pace.due(&waiting.message.grant, now)
		} else {
			now
		};
		if due > now && due < waiting.message.expires {
			waiting.at = due;
			queue.again(waiting);
			continue;
		}
		let message = &waiting.message;
		let answer = if due > now {
			None
		} else {
			post(&agent, message, alert, now)
		};
		// The gateway counts what it answers, but for a refusal of the budget
		// itself, whose `Retry-After` says when the budget has room again.
		if surface {
			match answer {
				Some((Verdict::Retry(Some(after)), 429)) => {
					pace.spent(&message.grant, Instant::now(), after);
				},
				Some((_, status)) if status != 0 && status != 429 => {
					pace.spend(&message.grant, Instant::now());
				},
				_ => {},
			}
		}
		let end = match answer {
			None => Some(End::Expired),
			Some((Verdict::Sent, _)) => {
				if let What::Surface { event: Event::Start | Event::Update, seq, .. } = message.what {
					taken.0.insert(message.grant.clone(), seq);
				}
				Some(End::Sent)
			},
			Some((Verdict::Forget, status)) => {
				queue.forget(&message.grant);
				pace.forget(&message.grant);
				taken.0.remove(&message.grant);
				Some(End::Forget(status))
			},
			Some((Verdict::Refuse, status)) => Some(End::Refused(status)),
			Some((Verdict::Missing, _)) => Some(End::Missing),
			Some((Verdict::Gone, _)) => Some(End::Gone),
			Some((Verdict::Retry(after), _)) => {
				let wait = backoff(waiting.attempt, roll()).max(after.unwrap_or_default());
				let at = Instant::now()
					.checked_add(wait)
					.filter(|&at| at < message.expires);
				match at {
					Some(at) => {
						waiting.attempt += 1;
						waiting.at = at;
						None
					},
					None => Some(End::Expired),
				}
			},
		};
		match end {
			Some(end) => {
				let told = waiting.message.what.told();
				report(Outcome { grant: waiting.message.grant, told, end });
			},
			None => queue.again(waiting),
		}
	}
}

/// The body of a notification's post.
#[derive(Serialize)]
struct Notify<'a> {
	/// The notification's id.
	id:       &'a str,
	/// What it is.
	kind:     Kind,
	/// The sealed text.
	sealed:   &'a str,
	/// How urgently it is delivered.
	priority: &'static str,
	/// How many seconds it stays worth delivering.
	ttl_s:    u64,
}

/// How urgently a message that is `urgent` or not is delivered, as the
/// gateway reads it.
const fn priority(urgent: bool) -> &'static str {
	if urgent { "high" } else { "normal" }
}

/// The body posting `message` with `ttl_s` seconds left to deliver it (a
/// live surface's state says no time: the gateway keeps its own), a surface's
/// alerting (`alert`) or not.
fn body(message: &Message, alert: bool, ttl_s: u64) -> String {
	match &message.what {
		What::Notify { kind, sealed } => {
			let notify =
				Notify { id: &message.id, kind: *kind, sealed, priority: kind.priority(), ttl_s };
			serde_json::to_string(&notify).unwrap_or_default()
		},
		// The state is JSON already and the rest needs no escaping.
		What::Surface { event, state, urgent, stale_s, dismiss_s, .. } => format!(
			"{{\"event\":\"{}\",\"state\":{state},\"alert\":{alert},\"priority\":\"{}\",\"stale_s\":\
			 {stale_s},\"dismiss_s\":{dismiss_s}}}",
			event.as_str(),
			priority(*urgent && (alert || matches!(event, Event::End))),
		),
	}
}

/// Posts `message` at `now`, a surface's state alerting (`alert`) or not:
/// what the gateway's answer means and its
/// status (0 when it was not reached, which is worth another try); `None`
/// when the message is no longer worth delivering.
fn post(
	agent: &ureq::Agent,
	message: &Message,
	alert: bool,
	now: Instant,
) -> Option<(Verdict, u16)> {
	let left = message.expires.saturating_duration_since(now);
	let ttl_s = left.as_secs();
	// A notification says its time in whole seconds and none is no time; a
	// surface's state says none and goes until its time is over.
	let over = match message.what {
		What::Notify { .. } => ttl_s == 0,
		What::Surface { .. } => left.is_zero(),
	};
	if over {
		return None;
	}
	let answer = agent
		.post(&message.url)
		.header("Authorization", &format!("Bearer {}", message.secret))
		.header("Content-Type", stencil_filetype::mime::APPLICATION_JSON)
		.send(body(message, alert, ttl_s).as_bytes());
	Some(match answer {
		Ok(response) => {
			let status = response.status().as_u16();
			let retry_after = response
				.headers()
				.get("retry-after")
				.and_then(|value| value.to_str().ok());
			let told = message.what.told();
			tracing::debug!(status, kind = told.as_str(), "the push gateway answered");
			let verdict = match told {
				Told::Notify(_) => verdict(status, retry_after),
				Told::Surface { .. } => surface_verdict(status, retry_after),
			};
			(verdict, status)
		},
		Err(error) => {
			tracing::debug!(%error, "cannot reach the push gateway");
			(Verdict::Retry(None), 0)
		},
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A message about notification `id` of grant `grant`, sealed as
	/// `sealed`.
	fn message(grant: &str, id: &str, sealed: &str) -> Message {
		Message {
			grant:   grant.to_owned(),
			url:     String::from("http://127.0.0.1:1/v1/grants/g/notify"),
			secret:  String::from("secret"),
			id:      id.to_owned(),
			what:    What::Notify { kind: Kind::NeedsYou, sealed: sealed.to_owned() },
			expires: Instant::now() + Duration::from_hours(1),
		}
	}

	/// A message giving grant `grant`'s live surface `state` with `event`.
	fn surface(grant: &str, event: Event, state: &str) -> Message {
		Message {
			grant:   grant.to_owned(),
			url:     String::from("http://127.0.0.1:1/v1/grants/g/activity"),
			secret:  String::from("secret"),
			id:      format!("{grant}.activity"),
			what:    What::Surface {
				event,
				seq: 7,
				state: state.to_owned(),
				call: Call::None,
				urgent: event == Event::End,
				stale_s: 180,
				dismiss_s: if event == Event::End { 240 } else { 0 },
				calls: Vec::new(),
			},
			expires: Instant::now() + Duration::from_mins(10),
		}
	}

	/// What waits in `message`: a notification's sealed text, a surface's
	/// state.
	fn carried(waiting: Waiting) -> String {
		match waiting.message.what {
			What::Notify { sealed, .. } => sealed,
			What::Surface { state, .. } => state,
		}
	}

	#[test]
	fn each_gateway_answer_ends_retries_or_forgets_as_the_contract_says() {
		assert_eq!(verdict(202, None), Verdict::Sent);
		for status in [500, 502, 503] {
			assert_eq!(verdict(status, Some("9")), Verdict::Retry(None), "{status}");
		}
		assert_eq!(verdict(429, None), Verdict::Retry(None));
		assert_eq!(verdict(429, Some(" 120 ")), Verdict::Retry(Some(Duration::from_mins(2))));
		assert_eq!(verdict(429, Some("Wed, 21 Oct 2026 07:28:00 GMT")), Verdict::Retry(None));
		for status in [401, 404, 410] {
			assert_eq!(verdict(status, None), Verdict::Forget, "{status}");
		}
		for status in [400, 409, 413, 422, 301] {
			assert_eq!(verdict(status, None), Verdict::Refuse, "{status}");
		}
	}

	#[test]
	fn a_surface_without_a_token_or_gone_ends_its_state_and_never_its_grant() {
		assert_eq!(surface_verdict(409, None), Verdict::Missing);
		assert_eq!(surface_verdict(410, None), Verdict::Gone);
		// Everything else is what it is for a notification.
		for status in [202, 400, 401, 404, 413, 422, 429, 500, 502, 503] {
			assert_eq!(surface_verdict(status, Some("7")), verdict(status, Some("7")), "{status}");
		}
		assert_eq!(surface_verdict(404, None), Verdict::Forget, "an unknown grant goes");
	}

	#[test]
	fn retries_wait_a_second_doubling_to_a_minute_within_half_of_it() {
		let wholes = [1, 2, 4, 8, 16, 32, 60, 60, 60];
		for (attempt, whole) in (0..).zip(wholes) {
			let whole = Duration::from_secs(whole);
			assert_eq!(backoff(attempt, 0), whole / 2, "{attempt}");
			for roll in [1, 499, 500, 12_345, u64::MAX] {
				let wait = backoff(attempt, roll);
				assert!(wait >= whole / 2 && wait <= whole, "{attempt} {roll}: {wait:?}");
			}
		}
		assert_eq!(backoff(0, 500), Duration::from_secs(1));
		assert_eq!(backoff(u32::MAX, 30_000), Duration::from_mins(1));
	}

	#[test]
	fn a_newer_message_ends_in_its_own_time_whatever_turn_it_takes() {
		let now = Instant::now();
		let mut queue = Queue::default();
		let later = now + Duration::from_mins(1);
		queue.put(Waiting {
			message: surface("g", Event::Update, "old"),
			attempt: 1,
			at:      later,
		});
		let mut message = surface("g", Event::Update, "new");
		message.expires = now + Duration::from_secs(30);
		let expires = message.expires;
		queue.put(Waiting { message, attempt: 0, at: now });
		assert_eq!(queue.next(), Some(expires));
		assert_eq!(queue.take_due(expires).map(carried).as_deref(), Some("new"));
	}

	#[test]
	fn a_turn_between_two_waits_does_not_shorten_the_gateways_retry_after() {
		let now = Instant::now();
		let retry = now + Duration::from_mins(20);
		let mut queue = Queue::default();
		let wait = |text| message("g", "g.pane-1", text);
		queue.put(Waiting { message: wait("first"), attempt: 1, at: retry });
		let mut turn = wait("");
		turn.what = What::Notify { kind: Kind::Finished, sealed: String::from("finished") };
		turn.expires = now + Kind::Finished.ttl();
		let expires = turn.expires;
		queue.put(Waiting { message: turn, attempt: 0, at: now });
		queue.put(Waiting { message: wait("second"), attempt: 0, at: now });
		assert_eq!(queue.take_due(expires).map(carried), None);
		assert_eq!(queue.take_due(retry).map(carried).as_deref(), Some("second"));
	}

	#[test]
	fn a_newer_message_replaces_the_one_waiting_for_the_same_notification_and_takes_its_turn() {
		let now = Instant::now();
		let later = now + Duration::from_secs(5);
		let mut queue = Queue::default();
		assert_eq!(queue.next(), None);
		// "old" failed three times and waits, as a `Retry-After` asked, until
		// `later`.
		queue.put(Waiting { message: message("g", "g.pane-1", "old"), attempt: 3, at: later });
		queue.put(Waiting { message: message("g", "g.pane-2", "other"), attempt: 0, at: now });
		queue.put(Waiting {
			message: message("h", "h.pane-1", "theirs"),
			attempt: 1,
			at:      later,
		});
		queue.put(Waiting { message: message("g", "g.pane-1", "new"), attempt: 0, at: now });
		assert_eq!(queue.next(), Some(now));
		assert_eq!(queue.take_due(now).map(carried).as_deref(), Some("other"));
		assert_eq!(
			queue.take_due(now).map(carried),
			None,
			"a newer message keeps the older one's wait"
		);
		assert_eq!(queue.next(), Some(later));
		assert_eq!(queue.take_due(later).map(carried).as_deref(), Some("theirs"));
		let new = queue
			.take_due(later)
			.expect("the newer message is due when the older one was");
		assert_eq!(new.attempt, 3, "and its count of failed tries");
		assert_eq!(carried(new), "new");
		// A grant that goes takes its messages along.
		queue.put(Waiting { message: message("g", "g.pane-3", "last"), attempt: 0, at: now });
		queue.put(Waiting { message: message("h", "h.pane-2", "kept"), attempt: 0, at: now });
		queue.forget("g");
		assert_eq!(queue.take_due(now).map(carried).as_deref(), Some("kept"));
		assert_eq!(queue.next(), None);
	}

	#[test]
	fn surface_states_keep_to_the_gateways_budget_of_a_burst_then_one_each_period() {
		let now = Instant::now();
		let mut pace = Pace::default();
		for post in 0..SURFACE_BURST {
			assert_eq!(pace.due("g", now), now, "post {post} of the burst");
			pace.spend("g", now);
		}
		assert_eq!(pace.due("g", now), now + SURFACE_EVERY, "the burst is spent");
		assert_eq!(pace.due("h", now), now, "another grant's budget is its own");
		// A refusal of the budget puts the next post where `Retry-After` says,
		// and one each period after it.
		let refused = now + Duration::from_secs(3);
		pace.spent("g", refused, Duration::from_secs(90));
		let admitted = refused + Duration::from_secs(90);
		assert_eq!(pace.due("g", refused), admitted);
		pace.spend("g", admitted);
		assert_eq!(pace.due("g", admitted), admitted + SURFACE_EVERY);
		// A grant quiet for its whole burst's worth has it back.
		let rested = admitted + SURFACE_EVERY.saturating_mul(SURFACE_BURST);
		assert_eq!(pace.due("g", rested), rested);
		pace.forget("g");
		assert_eq!(pace.due("g", admitted), admitted, "a forgotten grant owes nothing");
	}

	#[test]
	fn a_failed_turn_waiting_to_be_posted_goes_before_what_its_pane_did_next() {
		let now = Instant::now();
		let later = now + Duration::from_secs(5);
		let of = |kind, sealed: &str| {
			let what = What::Notify { kind, sealed: sealed.to_owned() };
			Waiting {
				message: Message { what, ..message("g", "g.pane-1", "") },
				attempt: 0,
				at:      now,
			}
		};
		let mut queue = Queue::default();
		queue.put(of(Kind::Failed, "failed"));
		queue.put(of(Kind::NeedsYou, "waits"));
		let mut failed = queue.take_due(now).expect("the failure first");
		// The gateway has no room: the wait does not overtake it, as the phone
		// drops what is older than the last it showed.
		(failed.attempt, failed.at) = (1, later);
		queue.again(failed);
		assert_eq!(queue.take_due(now).map(carried), None);
		// Nor does what takes the wait's place.
		queue.put(of(Kind::Clear, "over"));
		assert_eq!(queue.take_due(later).map(carried).as_deref(), Some("failed"));
		assert_eq!(queue.take_due(later).map(carried).as_deref(), Some("over"));
		// A newer failure stands for the older one.
		queue.put(of(Kind::Failed, "old"));
		queue.put(of(Kind::Failed, "new"));
		assert_eq!(queue.take_due(now).map(carried).as_deref(), Some("new"));
		assert_eq!(queue.next(), None);
	}

	#[test]
	fn a_surfaces_newer_state_replaces_its_older_one_and_no_notification() {
		let now = Instant::now();
		let mut queue = Queue::default();
		let waiting = |message| Waiting { message, attempt: 0, at: now };
		queue.put(waiting(surface("g", Event::Update, "{\"seq\":1}")));
		queue.put(waiting(message("g", "g.pane-1", "a wait")));
		queue.put(waiting(surface("h", Event::Update, "{\"seq\":9}")));
		queue.put(waiting(surface("g", Event::End, "{\"seq\":2}")));
		assert_eq!(queue.take_due(now).map(carried).as_deref(), Some("a wait"));
		assert_eq!(queue.take_due(now).map(carried).as_deref(), Some("{\"seq\":9}"));
		assert_eq!(queue.take_due(now).map(carried).as_deref(), Some("{\"seq\":2}"));
		assert_eq!(queue.take_due(now).map(carried), None);
	}

	#[test]
	fn a_post_says_what_the_gateway_reads() {
		let said: serde_json::Value =
			serde_json::from_str(&body(&message("g", "g.pane-12", "c2VhbGVk"), false, 3600))
				.expect("JSON");
		assert_eq!(
			said,
			serde_json::json!({
				"id": "g.pane-12",
				"kind": "needs-you",
				"sealed": "c2VhbGVk",
				"priority": "high",
				"ttl_s": 3600,
			})
		);
		let mut turn = message("g", "g.pane-12", "");
		turn.what = What::Notify { kind: Kind::Failed, sealed: String::new() };
		assert!(
			body(&turn, false, 600).contains(r#""kind":"failed","sealed":"","priority":"normal""#)
		);
	}

	#[test]
	fn a_surfaces_post_carries_its_state_as_json_with_what_the_gateway_requires() {
		let state = concat!(
			r#"{"state":"waiting","working":0,"waiting":1,"#,
			r#""since":5,"at":6,"seq":7,"sealed":"c2VhbGVk"}"#
		);
		let read = |message: &Message, alert: bool| -> serde_json::Value {
			serde_json::from_str(&body(message, alert, 600)).expect("JSON")
		};
		assert_eq!(
			read(&surface("g", Event::Update, state), true),
			serde_json::json!({
				"event": "update",
				"state": {
					"state": "waiting",
					"working": 0,
					"waiting": 1,
					"since": 5,
					"at": 6,
					"seq": 7,
					"sealed": "c2VhbGVk",
				},
				"alert": true,
				"priority": "normal",
				"stale_s": 180,
				"dismiss_s": 0,
			})
		);
		let end = read(&surface("g", Event::End, state), false);
		assert_eq!(
			(end["event"].as_str(), end["alert"].as_bool(), end["priority"].as_str()),
			(Some("end"), Some(false), Some("high"))
		);
		assert_eq!(end["dismiss_s"].as_u64(), Some(240));
		assert_eq!(read(&surface("g", Event::Start, state), true)["event"].as_str(), Some("start"));
	}

	#[test]
	fn verdict_preserves_gateway_retry_after_and_pace_spent_saturates_without_panic() {
		assert_eq!(verdict(429, Some("86400")), Verdict::Retry(Some(Duration::from_hours(24))));
		assert_eq!(
			verdict(429, Some("18446744073709551615")),
			Verdict::Retry(Some(Duration::from_secs(u64::MAX)))
		);

		let now = Instant::now();
		let mut pace = Pace::default();
		pace.spent("g", now, Duration::from_secs(600));
		assert_eq!(pace.due("g", now), now + Duration::from_secs(600));

		// Extreme delays must saturate to a far-future deadline rather than
		// panicking or dropping pacing (`due() == now`).
		pace.spent("g", now, Duration::MAX);
		assert!(pace.due("g", now) > now + Duration::from_hours(24));
		pace.spend("g", now);
		assert!(pace.due("g", now) > now + Duration::from_hours(24));
	}
}
