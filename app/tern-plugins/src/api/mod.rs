//! The `tern` module both contexts share.
//!
//! It holds identity, logging, JSON, base64, time, timers, key-value storage,
//! files, processes, HTTP requests, UI builders and parsers. Contexts add their
//! own members (`tern.block`, `tern.command`, …) to the table `install`
//! returns.
//!
//! Processes start on the blocking pool and run on the shared I/O runtime;
//! owners' blocking work ([`awaitable::Awaitable::off_thread`]) runs on
//! threads of its own and requests on a few shared ones ([`off_thread`]).
//! Results, and what a spawned child or a streamed request hands over as it
//! goes, wait in `State::finished` until [`finished`] hands them to the
//! callback or awaitable on the VM's thread.

use std::{
	collections::HashSet,
	rc::Rc,
	sync::Arc,
	time::{Duration, Instant},
};

use mlua::{Function, Lua, Table, Value};
use parking_lot::Mutex;
use stencil_thread::{Builder, Qos, Wake};

#[cfg(hosts)]
use crate::vm::Profile;
#[cfg(hosts)]
use crate::vm::children::{self, End};
use crate::vm::{Cap, ProcessExit, Ready, State};

pub(crate) mod awaitable;

mod backlog;
mod base64;
pub(crate) mod fetch;
pub(crate) mod fs;
pub(crate) mod i18n;
pub mod json;
pub(crate) mod kv;
mod log;
mod parse;
pub(crate) mod process;
#[cfg(all(unix, hosts))]
pub use process::set_login_path;
mod sha256;
pub(crate) mod timer;
mod ui;

/// Longest `timeout_ms` honored (a century): longer ones, `math.huge`
/// included, are this, which no clock overflows adding.
const MAX_TIMEOUT: Duration = Duration::from_hours(100 * 365 * 24);

/// A completed process or request, or what a spawned child or a streamed
/// request handed over, waiting for [`finished`].
pub(crate) struct Finished {
	/// Its callback's id.
	id:      u64,
	/// When it ended, in real time.
	at:      Instant,
	/// What it ended with.
	outcome: Outcome,
}

impl Finished {
	/// A child's `end` for its callback or awaitable `id`, ending now.
	#[cfg(hosts)]
	pub(crate) fn process(id: u64, end: End) -> Self {
		Self { id, at: Instant::now(), outcome: Outcome::Process(end) }
	}

	/// The end of spawned child `id`, ending now.
	#[cfg(hosts)]
	pub(crate) fn spawned(id: u64, end: End) -> Self {
		Self { id, at: Instant::now(), outcome: Outcome::Spawned(end) }
	}

	/// `output` of spawned child `id`, read now.
	#[cfg(hosts)]
	pub(crate) fn output(id: u64, output: process::Output) -> Self {
		Self { id, at: Instant::now(), outcome: Outcome::Output(output) }
	}
}

/// What a process or request ended with, or what a spawned child or a
/// streamed request handed over.
enum Outcome {
	/// `tern.process.run`'s end.
	#[cfg(hosts)]
	Process(End),
	/// What a `tern.process.spawn` child wrote.
	#[cfg(hosts)]
	Output(process::Output),
	/// `tern.process.spawn`'s end, after the last of its output.
	#[cfg(hosts)]
	Spawned(End),
	/// A streamed `tern.fetch`'s status and headers, before its body.
	Head(fetch::Head),
	/// A piece of a streamed `tern.fetch`'s body.
	Chunk(fetch::Chunk),
	/// `tern.fetch`'s whole response (its body empty when streamed), or why
	/// none arrived.
	Fetch(Result<fetch::Answer, fetch::Error>),
	/// An owner's blocking work: bytes (a Lua string), nothing (`nil`) or
	/// why it failed.
	Bytes(Result<Option<Vec<u8>>, String>),
}

/// Builds the `tern` table for the VM `state` belongs to.
pub(crate) fn install(lua: &Lua, state: &Rc<State>) -> mlua::Result<Table> {
	let tern = lua.create_table()?;
	tern.set("context", state.context.name())?;

	let plugin = lua.create_table()?;
	plugin.set("id", state.id.as_str())?;
	plugin.set("name", state.name.as_str())?;
	plugin.set("dir", state.dir.display().to_string())?;
	plugin.set("data", state.data.display().to_string())?;
	tern.set("plugin", plugin)?;

	let runtime = lua.create_table()?;
	runtime.set("os", std::env::consts::OS)?;
	runtime.set("jit", state.jit)?;
	tern.set("runtime", runtime)?;

	let clock = state.clock.clone();
	tern.set("now", lua.create_function(move |_, ()| Ok(clock.ms()))?)?;
	let gate = Rc::clone(state);
	tern.set(
		"getenv",
		lua.create_function(move |_, name: String| {
			gate.check(Cap::Env)?;
			Ok(std::env::var(name).ok())
		})?,
	)?;

	i18n::install(lua, &tern, state)?;
	log::install(lua, &tern, state)?;
	json::install(lua, &tern)?;
	base64::install(lua, &tern)?;
	sha256::install(lua, &tern)?;
	timer::install(lua, &tern, state)?;
	awaitable::install(lua, &tern, state)?;
	kv::install(lua, &tern, state)?;
	fs::install(lua, &tern, state)?;
	process::install(lua, &tern, state)?;
	fetch::install(lua, &tern, state)?;
	ui::install(lua, &tern)?;
	parse::install(lua, &tern)?;
	Ok(tern)
}

/// The processes and requests that ended since the last call and what
/// spawned children and streamed requests handed over, whose callbacks are
/// still registered, each with when it ended or was read on the VM's clock
/// ([`crate::clock::Clock::stamp`]).
pub(crate) fn finished(lua: &Lua, state: &State) -> Vec<(Instant, Ready)> {
	let done = take(state);
	let mut ready = Vec::with_capacity(done.len());
	// Streamed requests whose callback gets a call this round: their ends
	// wait for the next round, after those calls, which may stop them.
	let mut streamed = HashSet::new();
	let mut later = Vec::new();
	for Finished { id, at: ended, outcome } in done {
		let at = state.clock.stamp(ended);
		match outcome {
			#[cfg(hosts)]
			Outcome::Process(end) => {
				if state.profile == Profile::Carly {
					let ok = end
						.as_ref()
						.is_ok_and(|exit| exit.status == 0 && !exit.timed_out);
					state.process_outcomes.borrow_mut().push((id, ok));
				}
				match end {
					Err(error) if !state.callbacks.borrow().contains_key(&id) => {
						awaitable::settle(lua, state, id, Err(error));
					},
					end => answer(lua, state, id, at, "process", process::table(lua, &end), &mut ready),
				}
			},
			#[cfg(hosts)]
			Outcome::Output(output) => process::output(lua, state, id, at, &output, &mut ready),
			#[cfg(hosts)]
			Outcome::Spawned(end) => {
				ready.extend(process::ended(lua, state, id, &end).map(|r| (at, r)));
			},
			Outcome::Head(head) => fetch::head(lua, state, id, &head),
			Outcome::Chunk(chunk) => {
				if let Some(call) = fetch::chunk(lua, state, id, &chunk) {
					ready.push((at, call));
					streamed.insert(id);
				}
			},
			Outcome::Fetch(response) if streamed.contains(&id) => {
				later.push(Finished { id, at: ended, outcome: Outcome::Fetch(response) });
			},
			Outcome::Fetch(response) => {
				let response = fetch::end(state, id, response);
				answer(lua, state, id, at, "fetch", fetch::table(lua, &response), &mut ready);
			},
			Outcome::Bytes(result) => {
				let value = match result {
					Ok(Some(bytes)) => lua
						.create_string(bytes)
						.map(Value::String)
						.map_err(|error| error.to_string()),
					Ok(None) => Ok(Value::Nil),
					Err(error) => Err(error),
				};
				awaitable::settle(lua, state, id, value);
			},
		}
	}
	if !later.is_empty() {
		let mut queue = state.finished.lock();
		later.append(&mut queue);
		*queue = later;
		drop(queue);
		state.wake.wake();
	}
	ready
}

/// Hands `result` to callback or awaitable `id`: the callback's call (as
/// hook `hook`, due at `at`) joins `ready`, an awaitable settles.
fn answer(
	lua: &Lua,
	state: &State,
	id: u64,
	at: Instant,
	hook: &'static str,
	result: mlua::Result<Table>,
	ready: &mut Vec<(Instant, Ready)>,
) {
	let callback = state.callbacks.borrow_mut().remove(&id);
	match result {
		Ok(t) => match callback {
			Some((func, scope)) => {
				ready.push((at, Ready { hook, scope, func, args: vec![Value::Table(t)] }));
			},
			None => awaitable::settle(lua, state, id, Ok(Value::Table(t))),
		},
		Err(error) => {
			tracing::warn!(plugin = state.id, hook, %error, "cannot hand a result to Lua");
			if callback.is_none() {
				awaitable::settle(lua, state, id, Err(error.to_string()));
			}
		},
	}
}

/// What waits in `state.finished`, oldest first. What spawned children and
/// streamed requests hand over, and their ends, stay queued while their
/// hook (`process`, `fetch`) is paused: their backlogs stay full, so the
/// children wait on their pipes and the requests stop reading until the
/// pause ends.
fn take(state: &State) -> Vec<Finished> {
	let mut queue = state.finished.lock();
	let process = state.pausing("process");
	let fetch = state.pausing("fetch");
	if !process && !fetch {
		return std::mem::take(&mut *queue);
	}
	let streams = state.streams.borrow();
	let (wait, done) = std::mem::take(&mut *queue)
		.into_iter()
		.partition(|f| match &f.outcome {
			#[cfg(hosts)]
			Outcome::Output(_) | Outcome::Spawned(_) => process,
			Outcome::Head(_) | Outcome::Chunk(_) => fetch,
			Outcome::Fetch(_) => fetch && streams.contains_key(&f.id),
			#[cfg(hosts)]
			Outcome::Process(_) | Outcome::Bytes(_) => false,
			#[cfg(not(hosts))]
			Outcome::Bytes(_) => false,
		});
	*queue = wait;
	done
}

/// The ends of the processes among `done`, results a VM never took, as
/// `process_exit` events tell them; requests' results, spawned children's
/// output and children that never started are dropped.
pub(crate) fn orphaned(done: Vec<Finished>) -> Vec<ProcessExit> {
	done
		.into_iter()
		.filter_map(|f| match f.outcome {
			#[cfg(hosts)]
			Outcome::Process(end) | Outcome::Spawned(end) => children::orphaned(end),
			_ => None,
		})
		.collect()
}

/// Work [`off_thread`] hands to a thread: it runs, queues its outcome and
/// wakes the VM's owner.
type Job = Box<dyn FnOnce() + Send>;

/// Where a thread's outcomes for callback or awaitable `id` go: the VM's
/// `State::finished`, its owner woken after each.
struct Results {
	/// The callback or awaitable.
	id:       u64,
	/// The VM's `State::finished`.
	finished: Arc<Mutex<Vec<Finished>>>,
	/// Wakes the VM's owner.
	wake:     Wake,
}

impl Results {
	/// Queues `outcome`, happening now, and wakes the VM's owner.
	fn push(&self, outcome: Outcome) {
		self
			.finished
			.lock()
			.push(Finished { id: self.id, at: Instant::now(), outcome });
		self.wake.wake();
	}
}

/// Runs `work` on a thread `start` provides and registers `cb` for its
/// outcome: the thread queues it in `State::finished` and wakes the VM's
/// owner, which hands it over through [`finished`]. `work` may queue
/// outcomes of its own before (a streamed request's body).
///
/// # Errors
/// When `start` cannot start a thread (`cb` is dropped).
fn off_thread(
	state: &State,
	start: impl FnOnce(Job) -> std::io::Result<()>,
	id: u64,
	cb: Option<Function>,
	work: impl FnOnce(&Results) -> Outcome + Send + 'static,
) -> mlua::Result<()> {
	let results = Results { id, finished: Arc::clone(&state.finished), wake: state.wake.clone() };
	start(Box::new(move || {
		let outcome = work(&results);
		results.push(outcome);
	}))
	.map_err(mlua::Error::external)?;
	// Only the VM's thread drains `finished`, so registering after the
	// spawn cannot miss the outcome.
	if let Some(cb) = cb {
		state
			.callbacks
			.borrow_mut()
			.insert(id, (cb, state.callback_scope.get()));
	}
	Ok(())
}

/// [`off_thread`]'s start on a new thread of its own named `name`.
fn thread(name: &str) -> impl FnOnce(Job) -> std::io::Result<()> + '_ {
	move |job| Builder::new(name, Qos::User).spawn(job).map(drop)
}

/// Optional options and callback of a process or fetch call; rejects other
/// shapes.
fn opts_and_callback(
	opts: Value,
	cb: Option<Function>,
) -> Option<(Option<Table>, Option<Function>)> {
	match (opts, cb) {
		(Value::Function(cb), None) => Some((None, Some(cb))),
		(Value::Table(opts), cb) => Some((Some(opts), cb)),
		(Value::Nil, cb) => Some((None, cb)),
		_ => None,
	}
}

/// `opts.timeout_ms` as a duration of at most [`MAX_TIMEOUT`]; `None` when
/// absent or not positive.
///
/// # Errors
/// When `timeout_ms` is not a number.
fn timeout(opts: &Table) -> mlua::Result<Option<Duration>> {
	Ok(opts
		.get::<Option<f64>>("timeout_ms")?
		.filter(|ms| *ms > 0.0)
		.map(|ms| {
			Duration::try_from_secs_f64(ms / 1000.0).map_or(MAX_TIMEOUT, |t| t.min(MAX_TIMEOUT))
		}))
}
