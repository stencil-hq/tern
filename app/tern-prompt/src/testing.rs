//! Computing segments in tests: a directory, a shell environment and fresh
//! caches.

use std::path::PathBuf;

use stencil_term::ShellState;

use crate::{Cx, Host, Out, Segment, cx::Caches};

/// One pane's inputs for computing segments directly.
pub(crate) struct Fixture {
	/// The pane's directory.
	pub cwd:   PathBuf,
	/// The shell's state; `env` holds what [`Fixture::new`] was given.
	pub state: ShellState,
	/// The machine (detected; tests may change it).
	pub host:  Host,
	caches:    Caches,
}

impl Fixture {
	/// A pane in `cwd` whose shell reported `env` (`HOME`, `PATH`, …).
	pub(crate) fn new(cwd: impl Into<PathBuf>, env: &[(&str, &str)]) -> Self {
		let state = ShellState {
			env: env
				.iter()
				.map(|&(k, v)| (k.to_owned(), v.to_owned()))
				.collect(),
			..ShellState::default()
		};
		Self { cwd: cwd.into(), state, host: Host::detect(), caches: Caches::for_test(env) }
	}

	/// A context for computing `segment`.
	pub(crate) fn cx(&self, segment: &dyn Segment) -> Cx<'_> {
		Cx::new(&self.cwd, &self.state, &self.host, &self.caches, segment.watch().env)
	}

	/// `segment`'s value here.
	pub(crate) fn compute(&self, segment: &dyn Segment) -> Out {
		segment.compute(&self.cx(segment))
	}
}
