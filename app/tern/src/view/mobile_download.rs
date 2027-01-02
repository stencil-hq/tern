//! Downloads a regular file to a private copy, then exports it through the
//! system picker.

use stencil_i18n::{Arg, tr};
use stencil_kit::{ToastLevel, toast_level};
use stencil_window::system::DialogResult;

use super::{
	Tern,
	file::{self, ReadOwner},
};
use crate::{
	files::wire::{EntryKind, Error},
	session::file::FileRef,
};

/// The mobile document picker exports one file at a time.
pub(super) fn ready(app: &Tern) -> bool {
	app.tree.ops.export_progress.is_none()
}

/// Copies `source` from its host, keeping the copy until the picker answers.
pub(super) fn start(app: &mut Tern, source: FileRef) {
	if !ready(app) {
		app.system.beep();
		return;
	}
	app.tree.ops.export_progress = Some(app.ui.now);
	let title = tr!("stage.transfer.downloading_2", j_label = source.name());
	toast_level(&mut app.ui, ToastLevel::Info, &title, "");
	let check = source.clone();
	file::stat(app, &check, move |app, initial| {
		let initial = match initial {
			Ok(stat) if stat.kind == EntryKind::File => stat,
			Ok(_) => return finish(app, &source, Err(&Error::NotFile.to_string())),
			Err(error) => return finish(app, &source, Err(&error.to_string())),
		};
		let read = source.clone();
		file::stream_copy(app, ReadOwner::Export, &read, [], initial.size, move |app, result| {
			let copy = match result {
				Ok(copy) => copy,
				Err(error) => return finish(app, &source, Err(&error.to_string())),
			};
			let check = source.clone();
			file::stat(app, &check, move |app, current| {
				match current {
					Ok(current)
						if current.kind == initial.kind
							&& current.size == initial.size
							&& current.mtime == initial.mtime => {},
					Ok(_) => {
						return finish(app, &source, Err(&tr!("blocks.notebook.file_changed_on_disk")));
					},
					Err(error) => return finish(app, &source, Err(&error.to_string())),
				}
				app.system.export_file_then(
					copy.path().to_path_buf(),
					move |app: &mut Tern, result| {
						drop(copy);
						match result {
							DialogResult::Written(Err(error)) => finish(app, &source, Err(&error)),
							DialogResult::Written(Ok(saved)) => finish(app, &source, Ok(saved)),
							_ => finish(app, &source, Ok(false)),
						}
					},
				);
			});
		});
	});
}

/// Displays bytes already staged, throttled on the document clock.
pub(super) fn progress(app: &mut Tern, source: &FileRef, at: u64, size: u64) {
	let Some(last) = app.tree.ops.export_progress.as_mut() else {
		return;
	};
	if at != size && app.ui.now - *last < 500.0 {
		return;
	}
	*last = app.ui.now;
	let title = tr!("stage.transfer.downloading_2", j_label = source.name());
	let human = stencil_editor::file::human_size;
	let detail =
		tr!("stage.transfer.of_2", at = Arg::display(&human(at)), of = Arg::display(&human(size)));
	toast_level(&mut app.ui, ToastLevel::Info, &title, &detail);
}

fn finish(app: &mut Tern, source: &FileRef, result: Result<bool, &str>) {
	app.tree.ops.export_progress = None;
	match result {
		Ok(true) => toast_level(
			&mut app.ui,
			ToastLevel::Success,
			&tr!("stage.transfer.downloaded", j_label = source.name()),
			"",
		),
		Ok(false) => {},
		Err(error) => {
			let host = super::upload::host_name(app, source.host);
			let title = tr!(
				"stage.transfer.couldn_t_download_from",
				name = source.name(),
				j_host = host.as_str()
			);
			toast_level(&mut app.ui, ToastLevel::Error, &title, error);
		},
	}
}
