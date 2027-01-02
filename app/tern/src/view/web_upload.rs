//! Files uploads in the browser: retain the picked files as browser objects,
//! then read and acknowledge one bounded slice at a time.

use std::{collections::VecDeque, io, time::Duration};

use bytes::Bytes;
use js_sys::Uint8Array;
use stencil_i18n::{Arg, tr};
use stencil_kit::{ToastLevel, toast, toast_level};
use stencil_window::system::{DialogResult, OpenDialog, Pick};
use wasm_bindgen::{JsCast as _, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::File;
use web_time::Instant;

use super::{
	Tern,
	services::Capability,
	transfer_names::{remote_path, upload_names, validate_leaf},
};
use crate::{
	daemon::{client::Client, wire::PUT_CHUNK},
	session::hosts::{self, HostId},
};

/// Start the next listing only after the previous batch finished writing.
#[derive(Default)]
pub(super) struct Queue {
	pending:   VecDeque<Batch>,
	active:    Option<Active>,
	uncertain: Vec<Uncertain>,
}

/// The host, connection and directory belong to the picker request, not
/// whichever Files tree is showing when the user answers it.
struct Destination {
	host:   HostId,
	client: Client,
	dir:    String,
}

struct Batch {
	to:        Destination,
	host_name: String,
	files:     Vec<File>,
}

struct Active {
	label: String,
	host:  String,
	news:  flume::Receiver<News>,
}

enum News {
	Progress { sent: u64, total: u64 },
	Done { result: Result<String, Failure>, uncertain: Vec<Uncertain> },
}

struct Failure {
	name:  String,
	error: io::Error,
}

/// The daemon may still finish a Put whose answer never reached the tab.
/// Keep its target and temporary name unavailable to later batches here.
struct Uncertain {
	host: HostId,
	root: String,
	name: String,
	part: String,
}

/// Opens the system picker during the browser's user gesture.
pub(super) fn pick(app: &mut Tern, host: HostId, dir: String) {
	let name = app
		.session
		.host(host)
		.map_or_else(|| tr!("stage.upload.the_other_host").into_owned(), |host| host.name.clone());
	let report = |app: &mut Tern, error: &str| {
		let title = tr!("stage.transfer.couldn_t_upload_files_to", name = name.as_str());
		toast_level(&mut app.ui, ToastLevel::Error, &title, error);
	};
	let Some(client) = app.session.files_client(host) else {
		report(app, &tr!("stage.transfer.isn_t_connected", name = name.as_str()));
		return;
	};
	if !client.takes_put() {
		let to = tr!(
			"stage.upload.files_from",
			verb = "upload",
			hosts_this_machine = hosts::this_machine().as_ref(),
		);
		let old = super::hosts::too_old(&name, &to);
		report(app, &format!("{}. {}", old.title, old.detail));
		return;
	}
	let dialog =
		OpenDialog { pick: Pick::Files, multiple: true, file_backed: true, ..OpenDialog::default() };
	let to = Destination { host, client, dir };
	app.system
		.open_dialog_then(dialog, move |app: &mut Tern, result| {
			if let DialogResult::BrowserFiles(files) = result
				&& !files.is_empty()
			{
				app.web_upload
					.pending
					.push_back(Batch { to, host_name: name, files });
				next(app);
			}
		});
}

fn next(app: &mut Tern) {
	if app.web_upload.active.is_some() {
		return;
	}
	let Some(Batch { to, host_name, files }) = app.web_upload.pending.pop_front() else {
		return;
	};
	let wanted: Vec<_> = files.iter().map(|file| (file.name(), false)).collect();
	let what = match wanted.as_slice() {
		[(one, _)] => one.clone(),
		many => format!("{} items", many.len()),
	};
	let label =
		tr!("stage.transfer.to", what_names = Arg::display(&what), name = host_name.as_str());
	let title = tr!("stage.transfer.uploading", label = AsRef::<str>::as_ref(&label));
	toast_level(&mut app.ui, ToastLevel::Info, &title, "");
	let (tx, rx) = flume::unbounded();
	app.web_upload.active = Some(Active { label, host: host_name, news: rx });
	let mut uncertain = std::mem::take(&mut app.web_upload.uncertain);
	let wake = app.service_wake(Capability::Upload);
	spawn_local(async move {
		let tell = |news| {
			let _ = tx.send(news);
			wake.wake();
		};
		let result = upload(to, files, &wanted, &mut uncertain, &tell).await;
		tell(News::Done { result, uncertain });
	});
}

/// Paints outcomes on the app's turn, then starts the next queued batch.
pub(super) fn poll(app: &mut Tern) {
	while let Some(active) = &app.web_upload.active {
		let Ok(news) = active.news.try_recv() else {
			return;
		};
		match news {
			News::Progress { sent, total } => {
				let title = tr!("stage.transfer.uploading_2", j_label = active.label.as_str());
				let human = stencil_editor::file::human_size;
				let detail = tr!(
					"stage.transfer.of",
					human_sent = Arg::display(&human(sent)),
					human_total = Arg::display(&human(total)),
				);
				toast_level(&mut app.ui, ToastLevel::Info, &title, &detail);
			},
			News::Done { result, uncertain } => {
				match result {
					Ok(root) => toast(
						&mut app.ui,
						&tr!("stage.transfer.uploaded", j_label = active.label.as_str()),
						&root,
					),
					Err(Failure { name, error }) => {
						let title = tr!(
							"stage.transfer.couldn_t_upload_to",
							name = name.as_str(),
							j_host = active.host.as_str(),
						);
						toast_level(&mut app.ui, ToastLevel::Error, &title, &error.to_string());
					},
				}
				app.web_upload.active = None;
				app.web_upload.uncertain = uncertain;
				next(app);
			},
		}
	}
}

#[expect(clippy::future_not_send, reason = "picked File objects belong to the page")]
async fn upload(
	to: Destination,
	files: Vec<File>,
	wanted: &[(String, bool)],
	uncertain: &mut Vec<Uncertain>,
	tell: &dyn Fn(News),
) -> Result<String, Failure> {
	let (root, entries) = to
		.client
		.list_upload_dir(&to.dir)
		.await
		.map_err(|error| Failure { name: to.dir, error })?;
	let mut sizes = Vec::with_capacity(files.len());
	let mut total = 0u64;
	for (file, (name, _)) in files.iter().zip(wanted) {
		let fail = |error| Failure { name: name.clone(), error };
		validate_leaf(name, &root).map_err(fail)?;
		let size = file.size();
		// Blob offsets are JS numbers; require them to hold every byte
		// offset exactly before planning a transfer.
		if !(0.0..=9_007_199_254_740_991.0).contains(&size) {
			return Err(fail(io::Error::other("The file is too large to read in the browser")));
		}
		let size = size as u64;
		total = total
			.checked_add(size)
			.ok_or_else(|| fail(io::Error::other("The selected files are too large to upload")))?;
		sizes.push(size);
	}
	let names = upload_names(wanted, |name| {
		entries
			.iter()
			.any(|entry| entry.rel.eq_ignore_ascii_case(name))
			|| uncertain.iter().any(|old| {
				old.host == to.host
					&& old.root == root
					&& (old.name.eq_ignore_ascii_case(name) || old.part.eq_ignore_ascii_case(name))
			})
	});
	let mut sent = 0;
	let mut shown = Instant::now();
	for (((file, size), name), (original, _)) in files.into_iter().zip(sizes).zip(names).zip(wanted)
	{
		let target = remote_path(&root, &name);
		let target = target.to_string_lossy();
		let mut offset = 0;
		loop {
			let end = (offset + PUT_CHUNK as u64).min(size);
			let bytes = read(&file, offset, end)
				.await
				.map_err(|error| Failure { name: original.clone(), error })?;
			let done = end == size;
			if let Err(error) = to.client.put_web(&target, offset, bytes, done).await {
				if matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::ConnectionAborted) {
					uncertain.push(Uncertain {
						host: to.host,
						root,
						part: format!("{name}.part"),
						name,
					});
				}
				return Err(Failure { name: original.clone(), error });
			}
			sent += end - offset;
			if shown.elapsed() >= Duration::from_millis(500) {
				shown = Instant::now();
				tell(News::Progress { sent, total });
			}
			if done {
				break;
			}
			offset = end;
		}
	}
	Ok(root)
}

#[expect(clippy::future_not_send, reason = "the Blob and its reader belong to the page")]
async fn read(file: &File, offset: u64, end: u64) -> io::Result<Bytes> {
	if offset == end {
		return Ok(Bytes::new());
	}
	let blob = file
		.slice_with_f64_and_f64(offset as f64, end as f64)
		.map_err(read_error)?;
	let buffer = JsFuture::from(blob.array_buffer())
		.await
		.map_err(read_error)?;
	let chunk = Uint8Array::new(&buffer);
	if u64::from(chunk.length()) != end - offset {
		return Err(io::Error::other(tr!("blocks.notebook.file_changed_on_disk").into_owned()));
	}
	Ok(Bytes::from(chunk.to_vec()))
}

fn read_error(error: JsValue) -> io::Error {
	io::Error::other(
		error
			.dyn_ref::<js_sys::Error>()
			.map(|error| String::from(error.message()))
			.or_else(|| error.as_string())
			.unwrap_or_else(|| format!("{error:?}")),
	)
}
