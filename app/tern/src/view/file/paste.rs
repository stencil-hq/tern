//! Pastes into a rendered Markdown view: the clipboard's Markdown in place of
//! its plain text, and an image, saved beside its document (a note's: kept
//! with it by its host's hub) and linked there.

use stencil_editor::{FileHandle, markdown::MarkdownHandle};

use super::*;

/// The active file's mounted Markdown editor and its file policy owner.
fn markdown(app: &Tern) -> Option<(FileHandle, MarkdownHandle)> {
	let file = file_handle(app, app.session.focus_id()?)?;
	Some((file, file.view(&app.ui)?.markdown()?))
}

/// Whether the focused rendered Markdown view takes copied Markdown in
/// place of plain text ([`pasted_markdown`]).
pub fn takes_markdown(app: &Tern) -> bool {
	markdown(app).is_some_and(|(_, md)| {
		md.view(&app.ui)
			.is_some_and(|view| view.takes_markdown(&app.ui))
	})
}

/// Whether the keyboard is in a note's text, rendered or its source: an image
/// pasted there goes into the note, or an error message says why not
/// ([`paste_markdown_image`]).
pub fn takes_image(app: &Tern) -> bool {
	focused_note(app).is_some_and(|id| editing(app, id))
}

/// The focused block, when it shows a note.
fn focused_note(app: &Tern) -> Option<u64> {
	app.session
		.focus_id()
		.filter(|&id| shown_note(app, id).is_some())
}

/// The Markdown the focused Markdown view pastes from `clipboard`, if any.
///
/// The Markdown `clipboard` holds ([`stencil_ui::MARKDOWN_FLAVOR`]: what
/// copying rendered Markdown puts beside its plain text) when the focused
/// rendered Markdown view takes Markdown
/// ([`stencil_editor::markdown::MarkdownEditor::takes_markdown`]): what it
/// pastes in place of the text, so copied formatting pastes back.
pub fn pasted_markdown(app: &Tern, clipboard: &dyn stencil_window::Clipboard) -> Option<String> {
	if !takes_markdown(app) {
		return None;
	}
	clipboard
		.flavors(&[stencil_ui::MARKDOWN_FLAVOR])
		.into_iter()
		.find_map(|(_, bytes)| String::from_utf8(bytes).ok())
		.filter(|text| !text.is_empty())
}

/// Pastes clipboard `image` into the focused rendered Markdown view.
///
/// The view takes the paste (a paste without text) and asks for the image
/// ([`EditorPolicy::paste_image`](stencil_editor::EditorPolicy::paste_image)),
/// which is saved beside the document, or with the note, and inserted. A note
/// that cannot take it (it shows its source, it is read-only) says so. Returns
/// whether such a view has focus.
pub fn paste_markdown_image(app: &mut Tern, image: stencil_window::Image) -> bool {
	let note = focused_note(app);
	if note.is_some_and(|id| !rendered(app, id) && editing(app, id)) {
		note_image_failed(app);
		return true;
	}
	let Some((handle, _)) = markdown(app) else {
		return false;
	};
	app.ui
		.set_state(handle.root(), super::editor_host::PendingPastedImage(image));
	app.ui
		.handle_input(stencil_ui::InputEvent::Paste(String::new()));
	let unclaimed = app
		.ui
		.take_state::<super::editor_host::PendingPastedImage>(handle.root())
		.is_some();
	if unclaimed && note.is_some_and(|id| editing(app, id)) {
		note_image_failed(app);
	}
	true
}

/// The note file block `id` shows, if any.
pub(super) fn shown_note(app: &Tern, id: u64) -> Option<FileRef> {
	let file = &app.session.pane(id).and_then(Pane::file)?.file;
	file.is_note().then(|| file.clone())
}

/// Whether file block `id` shows its rendered view.
pub(super) fn rendered(app: &Tern, id: u64) -> bool {
	file_handle(app, id)
		.and_then(|handle| handle.view(&app.ui))
		.is_some_and(|view| view.mode() == Mode::Rendered)
}

/// Whether the keyboard is in file block `id`'s text.
fn editing(app: &Tern, id: u64) -> bool {
	file_handle(app, id)
		.and_then(|handle| handle.view(&app.ui))
		.is_some_and(|view| view.editing(&app.ui))
}

/// Says a pasted image did not go into its note.
fn note_image_failed(app: &mut Tern) {
	stencil_kit::toast_level(
		&mut app.ui,
		stencil_kit::ToastLevel::Error,
		&stencil_i18n::tr!("files_carly.file_editor_host.the_pasted_image_can_t_be_saved_here"),
		"",
	);
}

/// Saves the pasted image of block `id` beside its document as
/// `<doc-stem>-<n>.png` (the first free `n`): its name, relative to the
/// document. `None` for notes ([`save_with_note`]) and documents not on this
/// machine or not saved yet.
#[cfg(native)]
pub(super) fn save_pasted(app: &Tern, id: u64, image: &stencil_window::Image) -> Option<String> {
	let block = app.session.pane(id).and_then(Pane::file)?;
	let path = &block.file.path;
	if block.is_note() || path.is_empty() || !crate::session::hosts::on_this_machine(block.file.host)
	{
		return None;
	}
	let dir = block.file.dir();
	let stem = path.file_stem()?.to_string_lossy().into_owned();
	let mut png = Vec::new();
	stencil_image::encode_png(image.width, image.height, &image.pixels, &mut png)
		.inspect_err(|error| tracing::warn!(%error, "pasted image not encoded"))
		.ok()?;
	let name = (1..=i32::MAX)
		.map(|n| format!("{stem}-{n}.png"))
		.find(|name| !dir.join(name).exists())?;
	std::fs::write(dir.join(&name), png)
		.inspect_err(|error| tracing::warn!(%error, %name, "pasted image not saved"))
		.ok()?;
	Some(name)
}

/// `image` as a PNG a note's hub takes ([`wire::MAX_NOTE_IMAGE_BYTES`]), or
/// why not.
#[cfg(native)]
fn note_png(image: &stencil_window::Image) -> std::io::Result<Vec<u8>> {
	let mut png = Vec::new();
	stencil_image::encode_png(image.width, image.height, &image.pixels, &mut png)?;
	if png.len() > wire::MAX_NOTE_IMAGE_BYTES {
		return Err(std::io::Error::from(std::io::ErrorKind::FileTooLarge));
	}
	Ok(png)
}

/// A pasted image on its way into a note ([`save_with_note`]).
#[cfg_attr(not(native), allow(dead_code, reason = "only native clients paste images"))]
pub(super) struct NoteImage {
	/// Tells it from the others.
	key:              u64,
	/// The block it was pasted into.
	block:            u64,
	/// The note that block showed.
	note:             FileRef,
	/// How far it is.
	pub(super) stage: NoteImageStage,
}

/// How far a [`NoteImage`] is.
#[cfg_attr(not(native), allow(dead_code, reason = "only native clients paste images"))]
pub(super) enum NoteImageStage {
	/// Being encoded.
	Encoding,
	/// A PNG waiting for the host's images pasted before it.
	Ready(bytes::Bytes),
	/// Sent to the note's hub, which answers this ticket.
	Sent(u64),
}

/// Has the hub keeping `note`, which block `id` shows, keep pasted `image`
/// too, encoded off the window's thread; [`note_image_saved`] hears whether
/// it is there to link to.
///
/// A host is sent one image at a time, in the order pasted: several large
/// ones waiting would pass the budget at which its link closes.
#[cfg(native)]
pub(super) fn save_with_note(app: &mut Tern, id: u64, note: FileRef, image: stencil_window::Image) {
	/// Tells pasted images apart.
	static NEXT: AtomicU64 = AtomicU64::new(0);
	// Encoded only once the link is back, it would go in unexpectedly.
	if !app.files.client.reaches(note.host) {
		note_image_failed(app);
		return;
	}
	let key = NEXT.fetch_add(1, Ordering::Relaxed);
	app.files
		.note_images
		.push(NoteImage { key, block: id, note, stage: NoteImageStage::Encoding });
	worker_io(
		app,
		ReadOwner::Viewer(id),
		move || note_png(&image),
		move |app, png| note_image_encoded(app, key, png),
	);
}

/// Pasted image `key` is a PNG, or could not be made one.
#[cfg(native)]
fn note_image_encoded(app: &mut Tern, key: u64, png: std::io::Result<Vec<u8>>) {
	// Its host's link dropped meanwhile: it failed already.
	let Some(at) = app.files.note_images.iter().position(|i| i.key == key) else {
		return;
	};
	let host = app.files.note_images[at].note.host;
	match png {
		Ok(png) => app.files.note_images[at].stage = NoteImageStage::Ready(png.into()),
		Err(error) => {
			let NoteImage { block, .. } = app.files.note_images.remove(at);
			tracing::warn!(id = block, %error, "pasted image not encoded for its note");
			note_image_failed_in(app, block);
		},
	}
	send_note_image(app, host);
}

/// Sends `host` its next pasted image, unless one is on its way or still
/// being encoded.
fn send_note_image(app: &mut Tern, host: HostId) {
	while let Some(at) = app
		.files
		.note_images
		.iter()
		.position(|i| i.note.host == host)
	{
		let NoteImage { block, note, stage, .. } = &app.files.note_images[at];
		let NoteImageStage::Ready(png) = stage else {
			return;
		};
		let (block, note, png) = (*block, note.clone(), png.clone());
		if takes_images_of(app, block, &note) {
			let ticket = app.files.client.save_note_image(&note, png);
			app.files.note_images[at].stage = NoteImageStage::Sent(ticket);
			return;
		}
		app.files.note_images.remove(at);
		note_image_failed_in(app, block);
	}
}

/// Whether block `id` still shows `note` and may link to an image kept with
/// it: a Save As under way has read the text, so the new file would miss the
/// image.
fn takes_images_of(app: &Tern, id: u64, note: &FileRef) -> bool {
	shown_note(app, id).as_ref() == Some(note)
		&& app
			.files
			.doc_of_block(id)
			.is_none_or(|d| d.save_as != SaveAs::Pending)
}

/// Says the image pasted into block `id` did not go in, unless the block
/// closed: then there is nowhere to miss it.
fn note_image_failed_in(app: &mut Tern, id: u64) {
	if app.session.pane(id).is_some() {
		note_image_failed(app);
	}
}

/// The hub answered [`save_with_note`]'s `ticket`: links the image it kept
/// as `name` at the note's caret, or says it could not, and sends the host's
/// next one. Returns whether `ticket` was such an image.
pub(super) fn note_image_saved(app: &mut Tern, ticket: u64, name: Option<&str>) -> bool {
	let Some(at) = app
		.files
		.note_images
		.iter()
		.position(|i| matches!(i.stage, NoteImageStage::Sent(t) if t == ticket))
	else {
		return false;
	};
	let NoteImage { block, note, .. } = app.files.note_images.remove(at);
	// The block may show another file, or the note's source, by now.
	let linked = name.is_some_and(|name| {
		takes_images_of(app, block, &note)
			&& rendered(app, block)
			&& super::editor_host::insert_note_image(app, block, name)
	});
	if !linked {
		note_image_failed_in(app, block);
	}
	send_note_image(app, note.host);
	true
}

/// `host`'s link dropped: every image pasted into its notes and not linked
/// yet fails, so none goes in unexpectedly once the link is back.
pub(super) fn note_images_lost(app: &mut Tern, host: HostId) {
	let (lost, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut app.files.note_images)
		.into_iter()
		.partition(|i| i.note.host == host);
	app.files.note_images = kept;
	if !lost.is_empty() {
		tracing::warn!(host, images = lost.len(), "pasted images lost with their host's link");
	}
	if lost.iter().any(|i| app.session.pane(i.block).is_some()) {
		note_image_failed(app);
	}
}

/// How a document in folder `dir` links to `path`: relative to `dir`
/// (`img/a.png`, `../b.pdf`) when both are absolute and share more than
/// the root, else `None` (the path as given).
pub(super) fn relative_link(dir: &Path, path: &Path) -> Option<String> {
	use std::path::Component;
	if !dir.is_absolute() || !path.is_absolute() {
		return None;
	}
	let from: Vec<Component<'_>> = dir.components().collect();
	let to: Vec<Component<'_>> = path.components().collect();
	let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
	if !from[..common]
		.iter()
		.any(|c| matches!(c, Component::Normal(_)))
	{
		return None;
	}
	let mut parts: Vec<String> = vec![String::from(".."); from.len() - common];
	parts.extend(
		to[common..]
			.iter()
			.map(|c| c.as_os_str().to_string_lossy().into_owned()),
	);
	Some(parts.join("/"))
}
