//! A desktop logger must keep writing to its file while redirected stderr
//! stalls.

#![cfg(not(target_arch = "wasm32"))]

use std::{
	io::{self, BufRead, BufReader},
	path::Path,
	process::{Command, Stdio},
	time::Duration,
};

use stencil_thread::{Builder, Qos};
use stencil_trace::Config;

const CHILD: &str = "STENCIL_TRACE_STDERR_TEST_CHILD";
const READY: &str = "finished logging with stderr unread";
const FIRST: &str = "first warning before stderr fills";
const LAST: &str = "last warning with stderr still full";

#[test]
fn a_full_stderr_pipe_does_not_block_logging() {
	if let Some(dir) = std::env::var_os(CHILD) {
		stencil_trace::init(
			Config::new("Trace test", "probe")
				.with_env_prefix("STENCIL_TRACE_STDERR_TEST")
				.with_log_dir(Path::new(&dir))
				.with_buffered_stderr(),
		);
		tracing::warn!("{FIRST}");
		let payload = "x".repeat(8192);
		for _ in 0..512 {
			tracing::warn!("{payload}");
		}
		tracing::warn!("{LAST}");
		stencil_trace::flush();
		stencil_trace::outln!("{READY}");
		// Stay alive until the parent drains stderr or kills this stalled
		// process.
		io::stdin().read_line(&mut String::new()).unwrap();
		return;
	}

	let dir = tempfile::tempdir().unwrap();
	let mut child = Command::new(std::env::current_exe().unwrap())
		.args(["--exact", "a_full_stderr_pipe_does_not_block_logging", "--nocapture"])
		.env(CHILD, dir.path())
		.stdin(Stdio::piped())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.spawn()
		.unwrap();
	let stdout = child.stdout.take().unwrap();
	let stderr = child.stderr.take().unwrap();
	let (logged, progress) = flume::bounded(2);
	let reader = Builder::new("trace-test-pipes", Qos::User)
		.spawn(move || {
			let mut stdout = BufReader::new(stdout);
			if !(&mut stdout)
				.lines()
				.any(|line| line.unwrap().ends_with(READY))
			{
				return;
			}
			let _ = logged.send(());
			let mut lines = BufReader::new(stderr).lines();
			if lines
				.next()
				.is_some_and(|line| line.unwrap().ends_with(FIRST))
				&& lines.any(|line| line.unwrap().contains("stderr log lines dropped"))
			{
				let _ = logged.send(());
			}
			io::copy(&mut stdout, &mut io::sink()).unwrap();
		})
		.unwrap();
	let limit = Duration::from_secs(5);
	let logged = progress.recv_timeout(limit);
	let drained = logged.and_then(|()| progress.recv_timeout(limit));
	if drained.is_err() {
		child.kill().unwrap();
	}
	drop(child.stdin.take());
	let status = child.wait().unwrap();
	reader.join().unwrap();
	logged.expect("logging stalled before the parent read from stderr");
	drained.expect("stderr did not recover and report dropped lines");
	assert!(status.success());
	let log = std::fs::read_to_string(dir.path().join("probe.log")).unwrap();
	assert!(log.lines().last().unwrap().ends_with(LAST));
}
