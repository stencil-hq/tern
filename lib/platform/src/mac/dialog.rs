//! Native dialogs as sheets on the window: `NSOpenPanel`, `NSSavePanel`
//! (optionally followed by writing the chosen file) and `NSAlert`.
//!
//! Each request is presented from the main queue once the app callback that
//! asked for it has returned; its completion handler delivers
//! [`Event::Dialog`] through the view's normal dispatch. Control responses
//! end the same sheet and run that handler; open-panel paths are supplied
//! directly because AppKit has no reliable multiple-path preselection API.
//! A window that closed before its sheet showed or ended drops the answer.

use std::{
	cell::{Cell, RefCell},
	path::{Path, PathBuf},
	rc::Rc,
};

use block2::RcBlock;
use dispatch2::MainThreadBound;
use objc2::{
	ClassType as _, MainThreadMarker, MainThreadOnly, msg_send,
	rc::{Retained, Weak},
};
use objc2_app_kit::{
	NSAlert, NSAlertStyle, NSApplication, NSControlStateValueOff, NSControlStateValueOn,
	NSModalResponse, NSModalResponseCancel, NSModalResponseOK, NSOpenPanel, NSSavePanel, NSWindow,
};
use objc2_foundation::{NSArray, NSString, NSURL};
use objc2_uniform_type_identifiers::UTType;
use stencil_thread::{Builder, Qos};

use super::{post_main, view::StencilView};
use crate::{
	Contents, DialogId, DialogResponse, DialogResult, Event, FileFilter, HostError, MessageBox,
	MessageKind, OpenDialog, Pick, SaveDialog,
};

/// `NSAlertFirstButtonReturn`: the response of the first button; later
/// buttons count up from it.
const FIRST_BUTTON: NSModalResponse = 1000;

/// Native objects live until completion; their owner stays weak.
#[derive(Clone)]
enum Sheet {
	Open(Retained<NSOpenPanel>, Rc<RefCell<Option<Vec<PathBuf>>>>),
	Save(Retained<NSSavePanel>, Rc<RefCell<Option<PathBuf>>>),
	Message(Retained<NSAlert>, usize, Option<usize>),
}

struct Showing {
	id:    DialogId,
	view:  Weak<StencilView>,
	sheet: Sheet,
}

thread_local! {
	static SHOWING: RefCell<Vec<Showing>> = const { RefCell::new(Vec::new()) };
}

/// Remembers a sheet before beginning it (completion may be synchronous).
fn remember(view: &StencilView, id: DialogId, sheet: Sheet) {
	SHOWING.with(|showing| {
		let mut showing = showing.borrow_mut();
		showing.retain(|entry| entry.view.load().is_some_and(|view| view.is_attached()));
		showing.push(Showing { id, view: Weak::from(view), sheet });
	});
}

/// Drops the native handle before dispatching its result.
fn forget(id: DialogId) {
	SHOWING.with(|showing| showing.borrow_mut().retain(|entry| entry.id != id));
}

/// Whether the identified sheet is actually visible on this view's window.
pub fn is_showing(view: &StencilView, id: DialogId) -> bool {
	SHOWING.with(|showing| {
		showing.borrow().iter().any(|entry| {
			entry.id == id
				&& entry
					.view
					.load()
					.is_some_and(|owner| std::ptr::eq(&*owner, view))
				&& match &entry.sheet {
					Sheet::Open(panel, _) => panel.isVisible() && panel.sheetParent().is_some(),
					Sheet::Save(panel, _) => panel.isVisible() && panel.sheetParent().is_some(),
					Sheet::Message(alert, ..) => {
						alert.window().isVisible() && alert.window().sheetParent().is_some()
					},
				}
		})
	})
}

/// Ends the requested sheet through AppKit's normal completion handler.
pub fn answer(
	view: &StencilView,
	id: DialogId,
	answer: DialogResponse<'_>,
) -> Result<(), HostError> {
	if !is_showing(view, id) {
		return Err(HostError::Failed(stencil_i18n::tr!("dialog_error.none_showing").into_owned()));
	}
	let sheet = SHOWING.with(|showing| {
		showing
			.borrow()
			.iter()
			.find(|entry| {
				entry.id == id
					&& entry
						.view
						.load()
						.is_some_and(|owner| std::ptr::eq(&*owner, view))
			})
			.map(|entry| entry.sheet.clone())
	});
	let sheet = sheet.ok_or_else(|| {
		HostError::Failed(stencil_i18n::tr!("dialog_error.none_showing").into_owned())
	})?;
	let (window, response) = match (&sheet, answer) {
		(Sheet::Open(panel, forced), DialogResponse::Open(paths)) => {
			if paths.len() > 1 && !panel.allowsMultipleSelection() {
				return Err(HostError::Failed(
					stencil_i18n::tr!("dialog_error.single_selection").into_owned(),
				));
			}
			let window = panel.sheetParent();
			if window.is_none() {
				return Err(HostError::Failed(
					stencil_i18n::tr!("dialog_error.none_showing").into_owned(),
				));
			}
			*forced.borrow_mut() = Some(paths.to_vec());
			(window, NSModalResponseOK)
		},
		(Sheet::Save(panel, forced), DialogResponse::Save(path)) => {
			let path = if path.is_absolute() {
				path.to_path_buf()
			} else {
				std::env::current_dir()
					.map_err(|error| HostError::Failed(error.to_string()))?
					.join(path)
			};
			let name = path.file_name().ok_or_else(|| {
				HostError::Failed(stencil_i18n::tr!("dialog_error.missing_filename").into_owned())
			})?;
			let directory = path
				.parent()
				.and_then(NSURL::from_directory_path)
				.ok_or_else(|| {
					HostError::Failed(stencil_i18n::tr!("dialog_error.missing_directory").into_owned())
				})?;
			let window = panel.sheetParent();
			if window.is_none() {
				return Err(HostError::Failed(
					stencil_i18n::tr!("dialog_error.none_showing").into_owned(),
				));
			}
			panel.setDirectoryURL(Some(&directory));
			panel.setNameFieldStringValue(&NSString::from_str(&name.to_string_lossy()));
			*forced.borrow_mut() = Some(path);
			(window, NSModalResponseOK)
		},
		(Sheet::Message(alert, count, _), DialogResponse::Button { index, checked }) => {
			if index >= *count {
				return Err(HostError::Failed(stencil_i18n::tr!(
					"dialog_error.invalid_button",
					count = *count,
					index = index,
				)));
			}
			if checked.is_some() && !alert.showsSuppressionButton() {
				return Err(HostError::Failed(
					stencil_i18n::tr!("dialog_error.no_checkbox").into_owned(),
				));
			}
			let window = alert.window().sheetParent();
			if window.is_none() {
				return Err(HostError::Failed(
					stencil_i18n::tr!("dialog_error.none_showing").into_owned(),
				));
			}
			if let Some(checked) = checked
				&& let Some(checkbox) = alert.suppressionButton()
			{
				checkbox.setState(if checked {
					NSControlStateValueOn
				} else {
					NSControlStateValueOff
				});
			}
			(window, FIRST_BUTTON + index as NSModalResponse)
		},
		(Sheet::Open(panel, _), DialogResponse::Cancel) => {
			(panel.sheetParent(), NSModalResponseCancel)
		},
		(Sheet::Save(panel, _), DialogResponse::Cancel) => {
			(panel.sheetParent(), NSModalResponseCancel)
		},
		(Sheet::Message(alert, _, cancel), DialogResponse::Cancel) => {
			if cancel.is_none() {
				return Err(HostError::Failed(
					stencil_i18n::tr!("dialog_error.no_cancel").into_owned(),
				));
			}
			(alert.window().sheetParent(), NSModalResponseCancel)
		},
		_ => {
			return Err(HostError::Failed(
				stencil_i18n::tr!("dialog_error.wrong_answer").into_owned(),
			));
		},
	};
	let window = window.ok_or_else(|| {
		HostError::Failed(stencil_i18n::tr!("dialog_error.none_showing").into_owned())
	})?;
	match sheet {
		Sheet::Open(panel, _) => {
			window.endSheet_returnCode(&panel, response);
			panel.orderOut(None);
		},
		Sheet::Save(panel, _) => {
			window.endSheet_returnCode(&panel, response);
			panel.orderOut(None);
		},
		Sheet::Message(alert, ..) => {
			let sheet = alert.window();
			window.endSheet_returnCode(&sheet, response);
			sheet.orderOut(None);
		},
	}
	Ok(())
}

/// Shows an open panel for `dialog` as a sheet on `view`'s window;
/// [`DialogResult::Open`] follows.
pub fn open(view: &StencilView, dialog: &OpenDialog) -> DialogId {
	let id = DialogId::next();
	let dialog = dialog.clone();
	present(view, move |view, window| {
		let Some(panel) = open_panel(window.mtm()) else {
			tracing::warn!("macOS gave no open panel; the dialog answers as canceled");
			let result = DialogResult::Open { files: Vec::new(), blobs: Vec::new() };
			deliver(&Weak::from(view), id, result);
			return;
		};
		let (files, directories) = match dialog.pick {
			Pick::Files => (true, false),
			Pick::Directories => (false, true),
			Pick::Both => (true, true),
		};
		panel.setCanChooseFiles(files);
		panel.setCanChooseDirectories(directories);
		panel.setAllowsMultipleSelection(dialog.multiple);
		configure(
			&panel,
			dialog.title.as_deref(),
			dialog.message.as_deref(),
			dialog.button.as_deref(),
			dialog.directory.as_deref(),
			dialog.show_hidden,
		);
		if files
			&& let Some(types) = extensions(&dialog.filters)
				.as_deref()
				.and_then(content_types)
		{
			panel.setAllowedContentTypes(&types);
		}
		let forced = Rc::new(RefCell::new(None));
		remember(view, id, Sheet::Open(panel.clone(), Rc::clone(&forced)));
		let view = Weak::from(view);
		// Taken by the handler: breaks the panel → handler → panel cycle.
		let held = Cell::new(Some(panel.clone()));
		let handler = RcBlock::new(move |response: NSModalResponse| {
			let Some(panel) = held.take() else { return };
			forget(id);
			// AppKit cannot preselect several arbitrary URLs. A control
			// answer still completes here, after ending the real sheet.
			let files = if response == NSModalResponseOK {
				forced.borrow_mut().take().unwrap_or_else(|| {
					panel
						.URLs()
						.iter()
						.filter_map(|url| url.to_file_path())
						.collect()
				})
			} else {
				Vec::new()
			};
			deliver(&view, id, DialogResult::Open { files, blobs: Vec::new() });
		});
		panel.beginSheetModalForWindow_completionHandler(window, &handler);
	});
	id
}

/// A new open panel, or `None` when macOS gives none (seen on macOS 27),
/// on which objc2's `NSOpenPanel::openPanel` panics. The page file chooser
/// (`webview`) shares it.
pub(super) fn open_panel(_: MainThreadMarker) -> Option<Retained<NSOpenPanel>> {
	// SAFETY: `+[NSOpenPanel openPanel]` takes no arguments and returns a
	// panel or nil; the marker proves this runs on the main thread.
	unsafe { msg_send![NSOpenPanel::class(), openPanel] }
}

/// Shows a save panel for `dialog` as a sheet on `view`'s window;
/// [`DialogResult::Save`] follows, or, with `contents`, the chosen file is
/// written on a thread of its own and [`DialogResult::Written`] follows.
pub fn save(view: &StencilView, dialog: &SaveDialog, contents: Option<Contents>) -> DialogId {
	let id = DialogId::next();
	let dialog = dialog.clone();
	present(view, move |view, window| {
		// SAFETY: `+[NSSavePanel savePanel]` takes no arguments and returns
		// a panel or nil; this runs on the main thread.
		let panel: Option<Retained<NSSavePanel>> =
			unsafe { msg_send![NSSavePanel::class(), savePanel] };
		let Some(panel) = panel else {
			tracing::warn!("macOS gave no save panel; the dialog answers as canceled");
			let result = if contents.is_some() {
				DialogResult::Written(Ok(false))
			} else {
				DialogResult::Save(None)
			};
			deliver(&Weak::from(view), id, result);
			return;
		};
		panel.setCanCreateDirectories(true);
		configure(
			&panel,
			dialog.title.as_deref(),
			dialog.message.as_deref(),
			dialog.button.as_deref(),
			dialog.directory.as_deref(),
			dialog.show_hidden,
		);
		let extensions = extensions(&dialog.filters);
		if let Some(types) = extensions.as_deref().and_then(content_types) {
			panel.setAllowedContentTypes(&types);
		}
		if let Some(name) = &dialog.name {
			// The panel would append the type's preferred extension (`jpeg`
			// for `jpg`), not the filter's.
			let name = with_extension(name, extensions.as_deref());
			panel.setNameFieldStringValue(&NSString::from_str(&name));
		}
		let forced = Rc::new(RefCell::new(None));
		remember(view, id, Sheet::Save(panel.clone(), Rc::clone(&forced)));
		let view = Weak::from(view);
		let held = Cell::new(Some((panel.clone(), contents)));
		let handler = RcBlock::new(move |response: NSModalResponse| {
			let Some((panel, contents)) = held.take() else {
				return;
			};
			forget(id);
			let path = (response == NSModalResponseOK)
				.then(|| {
					forced
						.borrow_mut()
						.take()
						.or_else(|| panel.URL().and_then(|url| url.to_file_path()))
				})
				.flatten();
			match (contents, path) {
				(None, path) => deliver(&view, id, DialogResult::Save(path)),
				(Some(_), None) => deliver(&view, id, DialogResult::Written(Ok(false))),
				(Some(contents), Some(path)) => write_file(view.clone(), id, path, contents),
			}
		});
		panel.beginSheetModalForWindow_completionHandler(window, &handler);
	});
	id
}

/// Shows `message` as an alert sheet on `view`'s window;
/// [`DialogResult::Message`] follows.
pub fn message_box(view: &StencilView, message: &MessageBox) -> DialogId {
	let id = DialogId::next();
	let message = message.clone();
	present(view, move |view, window| {
		let alert = NSAlert::new(view.mtm());
		alert.setAlertStyle(style(message.kind));
		alert.setMessageText(&NSString::from_str(&message.message));
		if let Some(detail) = &message.detail {
			alert.setInformativeText(&NSString::from_str(detail));
		}
		let labels = if message.buttons.is_empty() {
			vec![stencil_i18n::tr!("dialog.ok").into_owned()]
		} else {
			message
				.buttons
				.iter()
				.map(|label| plain_label(label))
				.collect()
		};
		for (index, label) in labels.iter().enumerate() {
			let button = alert.addButtonWithTitle(&NSString::from_str(label));
			// Explicit equivalents replace AppKit's (Return on the first button,
			// Escape on one titled "Cancel").
			let key = if index == message.default {
				"\r"
			} else if Some(index) == message.cancel {
				"\u{1b}"
			} else {
				""
			};
			button.setKeyEquivalent(&NSString::from_str(key));
		}
		if let Some((label, checked)) = &message.checkbox {
			alert.setShowsSuppressionButton(true);
			if let Some(checkbox) = alert.suppressionButton() {
				checkbox.setTitle(&NSString::from_str(&plain_label(label)));
				checkbox.setState(if *checked {
					NSControlStateValueOn
				} else {
					NSControlStateValueOff
				});
			}
		}
		let count = labels.len();
		let (default, cancel) = (message.default, message.cancel);
		remember(view, id, Sheet::Message(alert.clone(), count, cancel));
		let view = Weak::from(view);
		let held = Cell::new(Some(alert.clone()));
		let handler = RcBlock::new(move |response: NSModalResponse| {
			let Some(alert) = held.take() else { return };
			forget(id);
			// AppKit runs this before it takes the sheet down: an answer that
			// keeps the main thread busy (restarting the session daemon) would
			// leave the alert on screen until it is done.
			alert.window().orderOut(None);
			let checked = alert.showsSuppressionButton()
				&& alert
					.suppressionButton()
					.is_some_and(|checkbox| checkbox.state() == NSControlStateValueOn);
			let button = button_for(response, count, default, cancel);
			deliver(&view, id, DialogResult::Message { button, checked });
		});
		if window.isVisible() {
			alert.beginSheetModalForWindow_completionHandler(window, Some(&handler));
		} else {
			// A window that is not on screen (an accessory's never is) has
			// nothing to hang a sheet on: the alert runs as a panel of its
			// own, in front of the app the user is in.
			let app = NSApplication::sharedApplication(window.mtm());
			app.unhide(None);
			#[allow(deprecated, reason = "`activate` does not focus unbundled (cargo run) apps")]
			app.activateIgnoringOtherApps(true);
			let response = alert.runModal();
			handler.call((response,));
		}
	});
	id
}

/// Runs `show` with the view and its window from the main queue, after the
/// current app callback returned; dropped when the window closed meanwhile.
fn present(view: &StencilView, show: impl FnOnce(&StencilView, &NSWindow) + 'static) {
	let bound = MainThreadBound::new((Weak::from(view), show), view.mtm());
	post_main(move || {
		let Some(mtm) = MainThreadMarker::new() else {
			return;
		};
		let (view, show) = bound.into_inner(mtm);
		if let Some(view) = view.load()
			&& view.is_attached()
			&& let Some(window) = view.window()
		{
			tracing::debug!("dialog presented");
			show(&view, &window);
		} else {
			tracing::debug!("dialog dropped, its window is gone");
		}
	});
}

/// Delivers a dialog's answer to its window's app, if the window is open.
fn deliver(view: &Weak<StencilView>, id: DialogId, result: DialogResult) {
	if let Some(view) = view.load() {
		tracing::debug!("dialog answered");
		view.dispatch(Event::Dialog { id, result });
	} else {
		tracing::debug!("dialog answer dropped, its window is gone");
	}
}

/// Writes `contents` to `path` on a thread of its own, then delivers
/// [`DialogResult::Written`] on the main thread.
fn write_file(view: Weak<StencilView>, id: DialogId, path: PathBuf, contents: Contents) {
	let Some(mtm) = MainThreadMarker::new() else {
		return;
	};
	let view = MainThreadBound::new(view, mtm);
	Builder::new("stencil-dialog-write", Qos::User)
		.spawn(move || {
			let span = tracing::debug_span!("dialog_write", bytes = contents.len()).entered();
			let result = std::fs::write(&path, &contents)
				.map(|()| true)
				.map_err(|error| error.to_string());
			if let Err(error) = &result {
				tracing::warn!(error = %error, "cannot write the saved file");
			}
			drop(span);
			post_main(move || {
				if let Some(mtm) = MainThreadMarker::new() {
					deliver(&view.into_inner(mtm), id, DialogResult::Written(result));
				}
			});
		})
		.expect("cannot spawn the dialog write thread");
}

/// Sets the settings shared by open and save panels.
fn configure(
	panel: &NSSavePanel,
	title: Option<&str>,
	message: Option<&str>,
	button: Option<&str>,
	directory: Option<&Path>,
	show_hidden: bool,
) {
	if let Some(title) = title {
		panel.setTitle(Some(&NSString::from_str(title)));
	}
	if let Some(message) = message {
		panel.setMessage(Some(&NSString::from_str(message)));
	}
	if let Some(button) = button {
		panel.setPrompt(Some(&NSString::from_str(&plain_label(button))));
	}
	if let Some(url) = directory.and_then(NSURL::from_directory_path) {
		panel.setDirectoryURL(Some(&url));
	}
	panel.setShowsHiddenFiles(show_hidden);
}

/// The content types of `extensions`, in order; `None` when none is valid.
fn content_types(extensions: &[String]) -> Option<Retained<NSArray<UTType>>> {
	let types: Vec<_> = extensions
		.iter()
		.filter_map(|extension| UTType::typeWithFilenameExtension(&NSString::from_str(extension)))
		.collect();
	(!types.is_empty()).then(|| NSArray::from_retained_slice(&types))
}

/// Every filter's extensions in order without leading `*.` or `.`, blanks
/// and repeats (ignoring case); `None` when any is `*` or none remain.
fn extensions(filters: &[FileFilter]) -> Option<Vec<String>> {
	let mut out: Vec<String> = Vec::new();
	for extension in filters.iter().flat_map(|filter| &filter.extensions) {
		let extension = extension.trim();
		let extension = extension
			.strip_prefix("*.")
			.or_else(|| extension.strip_prefix('.'))
			.unwrap_or(extension);
		if extension == "*" {
			return None;
		}
		if !extension.is_empty() && !out.iter().any(|seen| seen.eq_ignore_ascii_case(extension)) {
			out.push(extension.to_owned());
		}
	}
	(!out.is_empty()).then_some(out)
}

/// `name` with the first of `extensions` appended when it has none.
fn with_extension(name: &str, extensions: Option<&[String]>) -> String {
	match extensions.and_then(<[String]>::first) {
		Some(extension) if !name.is_empty() && Path::new(name).extension().is_none() => {
			format!("{name}.{extension}")
		},
		_ => name.to_owned(),
	}
}

/// The alert style of `kind`: critical (caution badge) for warnings and
/// errors, like Electron.
const fn style(kind: MessageKind) -> NSAlertStyle {
	match kind {
		MessageKind::None => NSAlertStyle::Warning,
		MessageKind::Info | MessageKind::Question => NSAlertStyle::Informational,
		MessageKind::Warning | MessageKind::Error => NSAlertStyle::Critical,
	}
}

/// The chosen button of `count` for an alert's `response`; any other end of
/// the sheet (the window closing) picks `cancel`, else `default`.
fn button_for(
	response: NSModalResponse,
	count: usize,
	default: usize,
	cancel: Option<usize>,
) -> usize {
	usize::try_from(response - FIRST_BUTTON)
		.ok()
		.filter(|&index| index < count)
		.unwrap_or_else(|| cancel.unwrap_or(default))
}

/// `label` without Windows access-key marks (`&&` is a literal `&`).
fn plain_label(label: &str) -> String {
	let mut out = String::with_capacity(label.len());
	let mut chars = label.chars();
	while let Some(ch) = chars.next() {
		if ch != '&' {
			out.push(ch);
		} else if let Some(next) = chars.next() {
			out.push(next);
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	fn filter(extensions: &[&str]) -> FileFilter {
		FileFilter {
			name:       String::from("Files"),
			extensions: extensions
				.iter()
				.map(|&extension| extension.to_owned())
				.collect(),
		}
	}

	#[test]
	fn extensions_merge_filters_in_order_without_dots_or_repeats() {
		let filters = [filter(&["png", "*.JPG", " .gif "]), filter(&["jpg", "", "webp"])];
		assert_eq!(extensions(&filters).unwrap(), ["png", "JPG", "gif", "webp"]);
	}

	#[test]
	fn a_wildcard_or_no_extension_allows_any_file() {
		assert_eq!(extensions(&[filter(&["png"]), filter(&["*"])]), None);
		assert_eq!(extensions(&[filter(&["*.*"])]), None);
		assert_eq!(extensions(&[filter(&[])]), None);
		assert_eq!(extensions(&[]), None);
	}

	#[test]
	fn save_names_without_an_extension_get_the_first_filters() {
		let extensions = [String::from("jpg"), String::from("png")];
		assert_eq!(with_extension("photo", Some(&extensions)), "photo.jpg");
		assert_eq!(with_extension("photo.png", Some(&extensions)), "photo.png");
		assert_eq!(with_extension("photo", None), "photo");
	}

	#[test]
	fn unknown_alert_responses_fall_back_to_cancel_then_default() {
		assert_eq!(button_for(FIRST_BUTTON + 2, 3, 0, Some(1)), 2);
		assert_eq!(button_for(FIRST_BUTTON + 3, 3, 0, Some(1)), 1);
		assert_eq!(button_for(-1000, 3, 2, None), 2);
	}
}
