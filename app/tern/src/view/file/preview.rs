//! The shared read policy for Quick Look and the Files block's embedded
//! preview.

use super::*;

pub(in crate::view) const TEXT_BYTES: u64 = 1 << 20;
const HEX_BYTES: u64 = 64 << 10;

/// Decode a text preview, dropping a partial last line in its *stored*
/// encoding.
pub(in crate::view) fn preview_text(
	kind: Kind,
	bytes: &[u8],
	cut: bool,
) -> Option<stencil_textbuf::encoding::Decoded> {
	use stencil_textbuf::encoding;
	if !(kind.is_text() || kind == Kind::Model)
		|| matches!(kind, Kind::Model | Kind::Markup) && stencil_filetype::sniff_binary(bytes)
	{
		return None;
	}
	let end = if !cut {
		bytes.len()
	} else if bytes.starts_with(b"\xff\xfe") || bytes.starts_with(b"\xfe\xff") {
		let little = bytes[0] == 0xff;
		bytes
			.chunks_exact(2)
			.rposition(|word| {
				let [a, b] = [word[0], word[1]];
				let code = if little {
					u16::from_le_bytes([a, b])
				} else {
					u16::from_be_bytes([a, b])
				};
				matches!(code, 10 | 13)
			})
			.map_or(bytes.len() & !1, |i| (i + 1) * 2)
	} else {
		bytes
			.iter()
			.rposition(|b| matches!(b, b'\n' | b'\r'))
			.map_or(bytes.len(), |i| i + 1)
	};
	Some(encoding::decode(&bytes[..end]))
}

/// A held text document can show source, even for a model. A byte-only
/// preview of the same type needs the binary viewer instead.
pub(in crate::view) fn preview_bytes(ui: &mut UiDocument, view: &mut FileView, bytes: &Arc<[u8]>) {
	if matches!(view.mode(), Mode::Source | Mode::Text) {
		view.set_mode(ui, None, view.kind().default_mode(true));
	}
	view.show_preview_bytes(ui, bytes, TEXT_BYTES as usize);
}

pub(in crate::view) enum PreviewData {
	/// A native player reads the file itself, or a streamed local copy.
	Player(Option<LocalCopy>),
	/// The platform opens the file; another host's path is never passed to it.
	External,
	/// A file on this machine that only a metadata card or the hex view
	/// shows, read a page at a time whatever its size.
	Pages(Arc<dyn stencil_editor::ByteSource>),
	TooLarge,
	Bytes(Vec<u8>),
}

/// What [`preview_file`] found.
pub(in crate::view) struct Previewed {
	pub kind:     Kind,
	/// The whole file's size in bytes.
	pub size:     u64,
	/// When it last changed, for the kinds a metadata card can show.
	pub modified: Option<String>,
	pub data:     PreviewData,
}

/// The ordinary model renderer consumes original bytes. Only read a
/// bounded text preview when the user asked for source and the header
/// permits it.
fn preview_kind(kind: Kind, path: &std::path::Path, head: &[u8], mode: Option<Mode>) -> Kind {
	match (kind, mode) {
		(Kind::Model, Some(Mode::Text | Mode::Source))
			if !stencil_filetype::sniff_binary(head)
				&& stencil_editor::binary_model(path, head).break_value() == Some(false) =>
		{
			Kind::Code
		},
		_ => kind,
	}
}

#[test]
fn source_requires_a_text_model_header() {
	use std::path::Path;
	let path = Path::new("cloud.pcd");
	let source = Some(Mode::Text);
	let ascii = b"# .PCD v0.7\nFIELDS x y z\nDATA ascii\n1 2 3";
	assert_eq!(preview_kind(Kind::Model, path, ascii, source), Kind::Code);
	assert_eq!(preview_kind(Kind::Model, path, ascii, None), Kind::Model);
	let pcd = b"# .PCD v0.7\nFIELDS x y z\nDATA binary\n\xcd\xcc\xcc=";
	assert_eq!(preview_kind(Kind::Model, path, pcd, source), Kind::Model);
	let renamed = b"# point cloud\nFIELDS x y z\nSIZE 4 4 4\nTYPE F F F\nDATA binary\n\xcd\xcc\xcc=";
	assert_eq!(preview_kind(Kind::Model, Path::new("points.txt"), renamed, source), Kind::Model);
	assert_eq!(preview_kind(Kind::Model, path, &pcd[..20], source), Kind::Model);
	let ply = b"ply\ncomment point\nformat  binary_little_endian 1.0\nend_header\n\xcd\xcc\xcc=";
	assert_eq!(preview_kind(Kind::Model, Path::new("a.ply"), ply, source), Kind::Model);
	let xml = b"<COLLADA><!--\nData exported by the artist\n--></COLLADA>";
	assert_eq!(preview_kind(Kind::Model, Path::new("a.dae"), xml, source), Kind::Code);
}

fn preview_end(reader: Kind, size: u64) -> u64 {
	if reader == Kind::Hex {
		size.min(HEX_BYTES)
	} else if reader.is_text() {
		size.min(TEXT_BYTES)
	} else {
		size
	}
}

#[test]
fn switching_from_model_source_to_the_mesh_expands_the_read() {
	let path = std::path::Path::new("mesh.ply");
	let header = b"ply\nformat ascii 1.0\nend_header\n";
	let size = 32 << 20;
	let end = |mode| preview_end(preview_kind(Kind::Model, path, header, Some(mode)), size);
	assert_eq!(end(Mode::Text), TEXT_BYTES);
	assert_eq!(end(Mode::Model), size);
}

/// Inspects the head before choosing a renderer or a read limit. `begin` can
/// decline a stale read or use a held text document. `finish` guards its own
/// late answers (the selected file may have changed during the body read).
pub(in crate::view) fn preview_file(
	app: &mut Tern,
	id: u64,
	target: &FileRef,
	initial: Option<(Kind, Mode)>,
	begin: impl FnOnce(&mut Tern, Kind, u64) -> bool + 'static,
	finish: impl FnOnce(&mut Tern, Result<Previewed, Failure>) + 'static,
) {
	let file = target.clone();
	let owner = ReadOwner::Viewer(id);
	cancel_reads(app, owner);
	inspect(app, owner, target, move |app, read| {
		let (head, size) = match read {
			Ok(read) => read,
			Err(err) => return finish(app, Err(failure(&err))),
		};
		let kind = stencil_editor::sniff(&file.path, &head);
		// A text extension's default isn't a request for model source.
		// When detection switches viewers, read for the new viewer too.
		let mode = initial.map(|(before, mode)| {
			if before == kind {
				mode
			} else {
				crate::session::file::preview_mode(kind, &file.path, &app.session.settings.files, None)
			}
		});
		// A source preview of a model needs the encoding declaration, which
		// may follow lengthy comments. Use the same bounded prefix as the
		// text preview, then reuse it if the model turns out to be binary.
		let end = size.min(TEXT_BYTES);
		let extend = kind == Kind::Model
			&& matches!(mode, Some(Mode::Text | Mode::Source))
			&& (head.len() as u64) < end
			&& !stencil_filetype::sniff_binary(&head);
		let extra = extend.then(|| file.clone());
		let present = move |app: &mut Tern, read: Result<Vec<u8>, wire::Error>| {
			let head = match read {
				Ok(head) => head,
				Err(err) => return finish(app, Err(failure(&err))),
			};
			// Keep the model's switch in the toolbar when reading its source.
			// The worker uses the real kind for text metadata and Hex for a
			// byte-only model, leaving those bytes untouched.
			let reader = preview_kind(kind, &file.path, &head, mode);
			// Never offer a mesh that exceeds the renderer's limit. A switch
			// back from a cut source preview will request the full model.
			let view = if kind == Kind::Model && size > stencil_code::limits::FULL {
				reader
			} else {
				kind
			};
			let decode = if reader == Kind::Model {
				Kind::Hex
			} else {
				view
			};
			if !begin(app, view, size) {
				return;
			}
			let kind = reader;
			let asked = file.clone();
			let read = move |app: &mut Tern, changed: Option<String>| {
				let source = ReadFrom::here(file.host, false, kind);
				if source == ReadFrom::Nowhere && kind == Kind::Audio {
					return finish(app, Err(browser_player_failure()));
				}
				let limit = if source == ReadFrom::Memory {
					WEB_VIDEO_MAX
				} else {
					stencil_code::limits::FULL
				};
				let done = move |app: &mut Tern, data: Result<PreviewData, wire::Error>| {
					let found =
						data.map(|data| Previewed { kind: decode, size, modified: changed, data });
					finish(app, found.map_err(|e| failure(&e)));
				};
				if kind == Kind::External {
					done(app, Ok(PreviewData::External));
				} else if matches!(kind, Kind::Audio | Kind::Video) && source == ReadFrom::Disk {
					done(app, Ok(PreviewData::Player(None)));
				} else if kind == Kind::Unsupported && source == ReadFrom::Disk {
					let path = file.path;
					worker_io(
						app,
						owner,
						move || stencil_editor::DiskBytes::open(&path),
						move |app, opened| {
							done(
								app,
								opened
									.map(|pages| PreviewData::Pages(Arc::new(pages)))
									.map_err(|e| wire::Error::Io(e.to_string())),
							);
						},
					);
				} else if !kind.is_text() && kind != Kind::Hex && size > limit {
					done(app, Ok(PreviewData::TooLarge));
				} else if matches!(kind, Kind::Audio | Kind::Video) && source == ReadFrom::Copy {
					stream_copy(app, owner, &file, head, size, move |app, copy| {
						done(app, copy.map(|c| PreviewData::Player(Some(c))));
					});
				} else {
					let end = preview_end(kind, size);
					if head.len() as u64 >= end {
						done(app, Ok(PreviewData::Bytes(head)));
					} else {
						read_through(app, owner, &file, head, end, move |app, read| {
							done(app, read.map(|(bytes, _)| PreviewData::Bytes(bytes)));
						});
					}
				}
			};
			// Only a metadata card names the time, so nothing else waits for it.
			if matches!(kind, Kind::External | Kind::Unsupported) {
				stat(app, &asked, move |app, found| {
					read(app, found.ok().map(|stat| modified(stat.mtime)));
				});
			} else {
				read(app, None);
			}
		};
		if let Some(extra) = extra {
			read_through(app, owner, &extra, head, end, move |app, read| {
				present(app, read.map(|(bytes, _)| bytes))
			});
		} else {
			present(app, Ok(head));
		}
	});
}
