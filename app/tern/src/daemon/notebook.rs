//! Notebook sessions' payloads ([`super::wire::Request::Notebook`],
//! [`super::wire::Reply::Notebook`]): JSON, as git sessions' are.
//!
//! A notebook block on another host holds a session with that host's
//! daemon, which runs the block's kernel ([`NotebookRequest::Start`]),
//! forwards its requests in order and sends its raw events back numbered
//! ([`NotebookReply::Event`]). A kernel outlives its window's connection:
//! when the window goes without closing, the daemon parks it under the
//! window's actor, window key, client nonce and block, keeping its events,
//! and the window's next connection adopts it
//! ([`NotebookRequest::Attach`]). Built on every target: the window side
//! runs everywhere.

use serde::{Deserialize, Serialize};
use stencil_notebook::{
	kernel::{self, FigureFormat, Info, Kind, RequestId},
	python::Interpreter,
	store::Export,
};

/// What a window asks a notebook session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotebookRequest {
	/// Adopt block `block`'s parked kernel, keyed by this client's actor, its
	/// window key, `nonce` and `block`, resuming after event `seq` (`None`:
	/// a reloaded tab, the backlog from its start). Live kernels are never
	/// adopted. Answered by [`NotebookReply::Attached`].
	Attach {
		/// The block.
		block: u64,
		/// The window's client nonce (`Client::nonce`).
		nonce: u128,
		/// The last event the window applied.
		seq:   Option<u64>,
	},
	/// Start a kernel for `block` (any kernel the session holds shuts
	/// down); `nonce` keys it when it parks. Answered by
	/// [`NotebookReply::Started`].
	Start {
		/// The block.
		block:         u64,
		/// The window's client nonce (`Client::nonce`).
		nonce:         u128,
		/// The interpreter (`None`: the automatic choice for `dir`).
		python:        Option<String>,
		/// The kernel's working directory (the notebook's folder).
		dir:           String,
		/// The default figure format.
		figure_format: FigureFormat,
	},
	/// A kernel request with the window's id (forwarded in order).
	Kernel(kernel::Request),
	/// Interrupt the running cell.
	Interrupt,
	/// End the kernel; the session stays.
	Shutdown,
	/// The interpreters for `dir` (folder environments, conda, pyenv, uv,
	/// `PATH`), answered by [`NotebookReply::Interpreters`].
	Interpreters {
		/// What the answer names.
		ticket: u64,
		/// The notebook's folder.
		dir:    String,
	},
	/// Write `notebook` (ipynb JSON) exported as `what` to `to` on the host,
	/// answered by [`NotebookReply::Done`].
	Export {
		/// What the answer names.
		ticket:   u64,
		/// The format.
		what:     Export,
		/// The target file.
		to:       String,
		/// The notebook (ipynb JSON).
		notebook: String,
	},
	/// Remove a notebook a rename left behind, with its checkpoint,
	/// answered by [`NotebookReply::Done`].
	Remove {
		/// What the answer names.
		ticket: u64,
		/// The `.ipynb` file.
		path:   String,
	},
	/// A free `Untitled[N].ipynb` in `dir` avoiding `taken`, answered by
	/// [`NotebookReply::Done`] with its path.
	Untitled {
		/// What the answer names.
		ticket: u64,
		/// The folder.
		dir:    String,
		/// The paths open notebooks hold.
		taken:  Vec<String>,
	},
	/// End the session; its kernel shuts down (not parked).
	Close,
}

/// A kernel the daemon runs, as a window takes it over.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Running {
	/// The interpreter it runs.
	pub python:      String,
	/// What it reported when ready (`None`: not ready yet).
	pub info:        Option<Info>,
	/// The highest request id forwarded: requests above it never reached
	/// the kernel.
	pub seen:        RequestId,
	/// The requests not answered yet.
	pub outstanding: Vec<(RequestId, Kind)>,
	/// The last event numbered.
	pub seq:         u64,
}

/// What a notebook session reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotebookReply {
	/// The answer to [`NotebookRequest::Attach`]; `None`: no parked kernel
	/// for this key (the daemon restarted, it was shut down, its time ran
	/// out, or its backlog overflowed).
	Attached {
		/// The kernel taken over.
		running: Option<Running>,
	},
	/// The answer to [`NotebookRequest::Start`].
	Started(Result<Running, String>),
	/// One raw kernel event (never `Status`), numbered from 1.
	Event {
		/// Its number.
		seq:   u64,
		/// The event.
		event: kernel::Event,
	},
	/// The answer to [`NotebookRequest::Interpreters`].
	Interpreters {
		/// The request.
		ticket: u64,
		/// The interpreters, or why not.
		found:  Result<Vec<Interpreter>, String>,
	},
	/// The answer to [`NotebookRequest::Export`], [`NotebookRequest::Remove`]
	/// and [`NotebookRequest::Untitled`] (`Some(path)`).
	Done {
		/// The request.
		ticket: u64,
		/// What came of it.
		result: Result<Option<String>, String>,
	},
	/// The session was refused (a cap, a device that can't run Python).
	Failed(String),
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use serde_json::Map;
	use stencil_notebook::{
		Output, Stream,
		kernel::{Event, Execute, FigureFormat, Info, KernelOrigin, Kind, Request},
		python::{Interpreter, Source},
		store::Export,
	};

	use super::{NotebookReply, NotebookRequest, Running};

	#[test]
	fn requests_round_trip() {
		for request in [
			NotebookRequest::Attach { block: 3, nonce: u128::MAX, seq: Some(41) },
			NotebookRequest::Attach { block: 3, nonce: 9, seq: None },
			NotebookRequest::Start {
				block:         3,
				nonce:         9,
				python:        Some(String::from("/usr/bin/python3")),
				dir:           String::from("/srv/nb"),
				figure_format: FigureFormat::Retina,
			},
			NotebookRequest::Kernel(Request::Execute {
				id:      4,
				code:    String::from("print(1)"),
				options: Execute::default(),
			}),
			NotebookRequest::Interrupt,
			NotebookRequest::Shutdown,
			NotebookRequest::Interpreters { ticket: 1, dir: String::from("/srv") },
			NotebookRequest::Export {
				ticket:   2,
				what:     Export::Markdown,
				to:       String::from("/srv/a.md"),
				notebook: String::from("{}"),
			},
			NotebookRequest::Remove { ticket: 3, path: String::from("/srv/a.ipynb") },
			NotebookRequest::Untitled {
				ticket: 4,
				dir:    String::from("/srv"),
				taken:  vec![String::from("/srv/Untitled.ipynb")],
			},
			NotebookRequest::Close,
		] {
			let json = serde_json::to_string(&request).unwrap();
			assert_eq!(serde_json::from_str::<NotebookRequest>(&json).unwrap(), request);
		}
	}

	#[test]
	fn replies_round_trip() {
		let info = Info {
			version:        String::from("3.14.7"),
			implementation: String::from("CPython"),
			origin:         KernelOrigin::Process {
				executable: PathBuf::from("/usr/bin/python3"),
				pid:        42,
			},
			env_name:       None,
			language_info:  Map::new(),
		};
		let running = Running {
			python:      String::from("/usr/bin/python3"),
			info:        Some(info),
			seen:        7,
			outstanding: vec![(7, Kind::Execute)],
			seq:         12,
		};
		for reply in [
			NotebookReply::Attached { running: Some(running.clone()) },
			NotebookReply::Attached { running: None },
			NotebookReply::Started(Ok(running)),
			NotebookReply::Started(Err(String::from("no python"))),
			NotebookReply::Event {
				seq:   13,
				event: Event::Output {
					request: 7,
					output:  Output::Stream { name: Stream::Stdout, text: String::from("1\n") },
				},
			},
			NotebookReply::Interpreters {
				ticket: 1,
				found:  Ok(vec![Interpreter {
					path:   PathBuf::from("/srv/.venv/bin/python"),
					label:  String::from(".venv"),
					source: Source::Venv,
				}]),
			},
			NotebookReply::Done { ticket: 4, result: Ok(Some(String::from("/srv/Untitled.ipynb"))) },
			NotebookReply::Done { ticket: 2, result: Err(String::from("denied")) },
			NotebookReply::Failed(String::from("This device can't run Python")),
		] {
			let json = serde_json::to_string(&reply).unwrap();
			assert_eq!(serde_json::from_str::<NotebookReply>(&json).unwrap(), reply);
		}
	}
}
