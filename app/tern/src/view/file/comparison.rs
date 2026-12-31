//! Read-only comparisons of an open buffer with a picked file or clipboard
//! text.

use std::{fs::File, io::Read};

use stencil_editor::compare::Source;
use stencil_window::system::OpenDialog;

use super::*;

/// Bound the amount of text sent through the editor's hunk comparison.
const MAX_BYTES: usize = 2 << 20;

/// The exact editor and request a dialog or clipboard reply belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
	pane: u64,
	doc:  u64,
	root: NodeId,
	seq:  u64,
}

/// Whether this pane has a complete text file to compare.
pub(in crate::view) fn available(app: &Tern, pane: u64) -> bool {
	app.files
		.doc_of_block(pane)
		.is_some_and(|doc| doc.load == Load::Ready && !doc.file.is_note() && doc.text.is_some())
		&& file_handle(app, pane)
			.and_then(|h| h.view(&app.ui))
			.is_some_and(|view| view.mode().is_text())
}

impl Target {
	fn request(app: &mut Tern, pane: u64) -> Option<Self> {
		if !available(app, pane) {
			return None;
		}
		let doc = app.files.doc_of_block(pane)?.id;
		let root = file_handle(app, pane)?.root();
		let seq = app.ui.state::<Self>(root).map_or(0, |last| last.seq + 1);
		let target = Self { pane, doc, root, seq };
		app.ui.set_state(root, target);
		Some(target)
	}

	fn current(self, app: &Tern) -> bool {
		focused(app) == Some(self.pane)
			&& app.ui.state::<Self>(self.root) == Some(&self)
			&& app
				.files
				.doc_of_block(self.pane)
				.is_some_and(|doc| doc.id == self.doc)
			&& available(app, self.pane)
	}

	fn show(self, app: &mut Tern, name: String, reference: Result<Rope, Error>) {
		if !self.current(app) {
			return;
		}
		let Some(text) = app
			.files
			.doc_of_block(self.pane)
			.and_then(|d| d.text.clone())
		else {
			return;
		};
		let text = text.borrow();
		let reference = reference.and_then(|rope| {
			if text.text.len().max(rope.len()) > MAX_BYTES {
				Err(Error::TooLarge)
			} else {
				Ok(rope)
			}
		});
		match reference {
			Ok(reference) => {
				FileHandle::from_root(self.root).with_view(&mut app.ui, |ui, view| {
					view.compare(ui, &text, reference, Source::Reference(name));
				});
			},
			Err(error) => stencil_kit::toast_level(
				&mut app.ui,
				stencil_kit::ToastLevel::Error,
				&error.label(),
				&name,
			),
		}
		drop(text);
		app.render();
	}

	/// Compare the clipboard's plain text, never pasting it into the editor.
	pub(in crate::view) fn clipboard(self, app: &mut Tern, text: Option<String>) {
		if !self.current(app) {
			return;
		}
		let reference = match text {
			None => Err(Error::NoClipboardText),
			Some(text) if text.len() > MAX_BYTES => Err(Error::TooLarge),
			Some(text) => Ok(Rope::from(text.as_str())),
		};
		self.show(app, stencil_i18n::tr!("files_carly.comparison.clipboard").into_owned(), reference);
	}
}

/// Requests the clipboard through the same host permission flow as Paste.
pub(super) fn clipboard(app: &mut Tern, pane: u64) {
	if let Some(target) = Target::request(app, pane) {
		app.input.paste = Some(crate::view::Paste::Compare(target));
	}
}

/// Opens a native file picker, with a default folder only for a local file.
pub(super) fn pick(app: &mut Tern, pane: u64) {
	let Some(target) = Target::request(app, pane) else {
		return;
	};
	let directory = app
		.files
		.doc_of_block(pane)
		.filter(|doc| crate::session::hosts::on_this_machine(doc.file.host))
		.and_then(|doc| doc.file.path.parent())
		.map(Path::to_path_buf);
	app.system.open_dialog_then(
		OpenDialog { directory, ..OpenDialog::default() },
		move |app: &mut Tern, result| {
			let DialogResult::Open { files, blobs } = result else {
				return;
			};
			if !target.current(app) {
				return;
			}
			if let Some(path) = files.into_iter().next() {
				let name = path
					.file_name()
					.unwrap_or(path.as_os_str())
					.to_string_lossy()
					.into_owned();
				load(app, target, name, move || {
					let file = File::open(path).map_err(Error::Read)?;
					let meta = file.metadata().map_err(Error::Read)?;
					if !meta.is_file() {
						return Err(Error::NotText);
					}
					if meta.len() > MAX_BYTES as u64 {
						return Err(Error::TooLarge);
					}
					let mut bytes = Vec::new();
					file
						.take(MAX_BYTES as u64 + 1)
						.read_to_end(&mut bytes)
						.map_err(Error::Read)?;
					decode(&bytes)
				});
			} else if let Some(blob) = blobs.into_iter().next() {
				load(app, target, blob.name, move || decode(&blob.bytes));
			}
		},
	);
}

fn load(
	app: &mut Tern,
	target: Target,
	name: String,
	read: impl FnOnce() -> Result<Rope, Error> + Send + 'static,
) {
	worker_io(app, ReadOwner::Viewer(target.pane), read, move |app, result| {
		target.show(app, name, result);
	});
}

fn decode(bytes: &[u8]) -> Result<Rope, Error> {
	if bytes.len() > MAX_BYTES {
		return Err(Error::TooLarge);
	}
	if stencil_filetype::sniff_binary(bytes)
		|| stencil_filetype::FileType::from_signature(bytes).is_some_and(|ty| ty.is_binary())
	{
		return Err(Error::NotText);
	}
	Ok(stencil_textbuf::encoding::decode(bytes).rope)
}

enum Error {
	Read(std::io::Error),
	NotText,
	TooLarge,
	NoClipboardText,
}

impl Error {
	fn label(&self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Read(error) => {
				stencil_i18n::tr!("files_carly.comparison.read_failed", error = error.to_string())
					.into()
			},
			Self::NotText => stencil_i18n::tr!("files_carly.comparison.not_text"),
			Self::TooLarge => stencil_i18n::tr!("files_carly.comparison.too_large"),
			Self::NoClipboardText => stencil_i18n::tr!("files_carly.comparison.no_clipboard_text"),
		}
	}
}
