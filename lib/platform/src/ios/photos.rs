//! The Photos picker (`PHPickerViewController`): an [`OpenDialog`] asking
//! for [`PickSource::Photos`](crate::PickSource::Photos) picks pictures and
//! videos from the photo library, without the app holding access to it. The
//! chosen pictures answer as [`DialogResult::Open`]'s blobs, in the order
//! chosen: each in the first type programs read that it has (PNG, JPEG,
//! GIF, WebP), a HEIC photo transcoded to JPEG by the picker (its
//! compatible representation), else as the picture it is. The chosen
//! videos, which may not fit in memory, answer as its files, copied to the
//! app's temporary storage ([`inbox::keep`]).

use std::{
	cell::RefCell,
	io,
	path::PathBuf,
	sync::Arc,
	time::{SystemTime, UNIX_EPOCH},
};

use block2::RcBlock;
use dispatch2::{DispatchQueue, MainThreadBound};
use objc2::{
	DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, extern_protocol,
	msg_send,
	rc::{Allocated, Retained},
	runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol},
};
use objc2_foundation::{NSArray, NSData, NSError, NSString, NSURL};
use parking_lot::Mutex;
use stencil_filetype::clipboard::CHAT_PICTURES;

use super::{app::StencilViewController, inbox, text::ns, view::StencilView};
use crate::{Blob, DialogId, DialogResult, Event, OpenDialog};

#[link(name = "PhotosUI", kind = "framework")]
unsafe extern "C" {}

/// `PHPickerConfigurationAssetRepresentationModeCompatible`: the picker
/// transcodes what other apps may not read (HEIC photos to JPEG).
const COMPATIBLE: isize = 2;
/// `PHPickerConfigurationSelectionOrdered`: number the selections and
/// deliver the results in tap order, not library order.
const ORDERED: isize = 1;
/// The type every video conforms to.
const MOVIE: &str = "public.movie";

extern_protocol!(
	/// `PHPickerViewControllerDelegate`.
	unsafe trait PHPickerViewControllerDelegate: NSObjectProtocol {}
);

/// Instance variables of [`PhotosDelegate`].
pub struct PhotosIvars {
	/// The request's id.
	id:     DialogId,
	/// The view the answer goes to.
	target: Arc<MainThreadBound<Retained<StencilView>>>,
}

thread_local! {
	/// The delegates of the pickers shown (UIKit holds them weakly).
	static PICKERS: RefCell<Vec<Retained<PhotosDelegate>>> = const { RefCell::new(Vec::new()) };
}

define_class!(
	// SAFETY:
	// - NSObject has no subclassing requirements.
	// - `PhotosDelegate` does not implement `Drop`.
	#[unsafe(super(NSObject))]
	#[thread_kind = MainThreadOnly]
	#[ivars = PhotosIvars]
	struct PhotosDelegate;

	// SAFETY: `NSObjectProtocol` has no safety requirements.
	unsafe impl NSObjectProtocol for PhotosDelegate {}

	// SAFETY: the signature matches `PHPickerViewControllerDelegate`'s one
	// required method.
	unsafe impl PHPickerViewControllerDelegate for PhotosDelegate {
		#[unsafe(method(picker:didFinishPicking:))]
		fn did_finish(&self, picker: &AnyObject, results: &NSArray<AnyObject>) {
			// SAFETY: the picker is a view controller this app presented.
			let _: () = unsafe {
				msg_send![picker, dismissViewControllerAnimated: true, completion: std::ptr::null::<AnyObject>()]
			};
			let id = self.ivars().id;
			let target = Arc::clone(&self.ivars().target);
			PICKERS.with_borrow_mut(|pickers| pickers.retain(|p| p.ivars().id != id));
			load(id, target, &results.to_vec());
		}
	}
);

/// Shows the Photos picker for `dialog` (one item, or several when it
/// allows); the answer arrives once every chosen one loaded.
pub fn open(
	view: &StencilView,
	controller: &StencilViewController,
	dialog: &OpenDialog,
) -> DialogId {
	let id = DialogId::next();
	let mtm = view.mtm();
	let (Some(config_class), Some(filter_class), Some(picker_class)) = (
		AnyClass::get(c"PHPickerConfiguration"),
		AnyClass::get(c"PHPickerFilter"),
		AnyClass::get(c"PHPickerViewController"),
	) else {
		tracing::warn!("PhotosUI is missing: no Photos picker");
		answer(id, &view.retain(), Vec::new(), Vec::new());
		return id;
	};
	// SAFETY: PHPickerConfiguration's designated initializer and setters,
	// with the types they take; `imagesFilter` and `videosFilter` are class
	// properties, `anyFilterMatchingSubfilters:` takes an array of filters;
	// `initWithConfiguration:` copies the configuration.
	let picker: Retained<AnyObject> = unsafe {
		let config: Retained<AnyObject> = msg_send![config_class, new];
		let images: Retained<AnyObject> = msg_send![filter_class, imagesFilter];
		let videos: Retained<AnyObject> = msg_send![filter_class, videosFilter];
		let either = NSArray::from_retained_slice(&[images, videos]);
		let filter: Retained<AnyObject> =
			msg_send![filter_class, anyFilterMatchingSubfilters: &*either];
		let _: () = msg_send![&*config, setFilter: &*filter];
		let _: () = msg_send![&*config, setSelectionLimit: isize::from(!dialog.multiple)];
		if dialog.multiple {
			let _: () = msg_send![&*config, setSelection: ORDERED];
		}
		let _: () = msg_send![&*config, setPreferredAssetRepresentationMode: COMPATIBLE];
		let picker: Allocated<AnyObject> = msg_send![picker_class, alloc];
		msg_send![picker, initWithConfiguration: &*config]
	};
	let ivars = PhotosIvars { id, target: Arc::new(MainThreadBound::new(view.retain(), mtm)) };
	let this = PhotosDelegate::alloc(mtm).set_ivars(ivars);
	// SAFETY: `NSObject`'s designated initializer.
	let delegate: Retained<PhotosDelegate> = unsafe { msg_send![super(this), init] };
	PICKERS.with_borrow_mut(|pickers| pickers.push(delegate.clone()));
	tracing::debug!(id = id.0, multiple = dialog.multiple, "photos picker shown");
	// SAFETY: the delegate is kept in `PICKERS` until it answers; presenting
	// a fresh controller from the window's root.
	unsafe {
		let _: () = msg_send![&*picker, setDelegate: &*delegate];
		let _: () = msg_send![
			controller,
			presentViewController: &*picker,
			animated: true,
			completion: std::ptr::null::<AnyObject>()
		];
	}
	id
}

/// A chosen item, loaded.
enum Picked {
	/// A picture's contents.
	Picture(Blob),
	/// Where a video's copy is.
	Video(PathBuf),
}

/// The items still loading, by place in the choice.
struct Loading {
	/// One per chosen item: `None` until it loads (or failed to).
	items: Vec<Option<Picked>>,
	/// How many have yet to answer.
	left:  usize,
}

/// One request's answer while its items load.
struct Pending {
	/// The request's id.
	id:      DialogId,
	/// The view the answer goes to.
	target:  Arc<MainThreadBound<Retained<StencilView>>>,
	/// What loaded so far.
	loading: Mutex<Loading>,
}

impl Pending {
	/// Item `at` loaded, or failed to (`None`), on any thread: the last one
	/// answers the request.
	fn loaded(&self, at: usize, item: Option<Picked>) {
		let mut loading = self.loading.lock();
		loading.items[at] = item;
		loading.left -= 1;
		if loading.left > 0 {
			return;
		}
		let items = std::mem::take(&mut loading.items);
		drop(loading);
		let (mut files, mut blobs) = (Vec::new(), Vec::new());
		for item in items.into_iter().flatten() {
			match item {
				Picked::Picture(blob) => blobs.push(blob),
				Picked::Video(path) => files.push(path),
			}
		}
		dispatch(self.id, Arc::clone(&self.target), files, blobs);
	}
}

/// Loads each picker result's item (`NSItemProvider`, off the main thread)
/// and answers request `id` once all have.
fn load(
	id: DialogId,
	target: Arc<MainThreadBound<Retained<StencilView>>>,
	results: &[Retained<AnyObject>],
) {
	if results.is_empty() {
		// Canceled.
		dispatch(id, target, Vec::new(), Vec::new());
		return;
	}
	let pending = Arc::new(Pending {
		id,
		target,
		loading: Mutex::new(Loading {
			items: results.iter().map(|_| None).collect(),
			left:  results.len(),
		}),
	});
	for (at, result) in results.iter().enumerate() {
		// SAFETY: a PHPickerResult's item provider.
		let provider: Retained<AnyObject> = unsafe { msg_send![&**result, itemProvider] };
		// A Live Photo is its picture, whatever else it offers.
		if !conforms(&provider, "public.image") && conforms(&provider, MOVIE) {
			load_video(&provider, at, Arc::clone(&pending));
		} else {
			load_picture(&provider, at, Arc::clone(&pending));
		}
	}
}

/// Whether `provider` has a representation conforming to type `uti`.
fn conforms(provider: &AnyObject, uti: &str) -> bool {
	// SAFETY: takes a type identifier, answers a BOOL.
	unsafe { msg_send![provider, hasItemConformingToTypeIdentifier: &*ns(uti)] }
}

/// Loads `provider`'s picture as item `at` of `pending`.
fn load_picture(provider: &AnyObject, at: usize, pending: Arc<Pending>) {
	// SAFETY: an `NSString` property, possibly nil.
	let suggested: Option<Retained<NSString>> = unsafe { msg_send![provider, suggestedName] };
	let stem = suggested.map_or_else(|| String::from("Photo"), |s| s.to_string());
	let picture = CHAT_PICTURES
		.iter()
		.find(|picture| conforms(provider, picture.apple));
	let (uti, mime) = picture.map_or(("public.image", ""), |p| (p.apple, p.kind.mime()));
	let name = match picture.and_then(|p| p.kind.extension()) {
		Some(ext) => format!("{stem}.{ext}"),
		None => stem,
	};
	let handler = RcBlock::new(move |data: *mut NSData, _error: *mut NSError| {
		// SAFETY: the provider hands a valid `NSData` or nil, alive for
		// the block's run.
		let bytes = unsafe { data.as_ref() }.map(NSData::to_vec);
		if bytes.is_none() {
			tracing::warn!(at, "a chosen picture didn't load");
		}
		let picture = bytes.map(|b| {
			Picked::Picture(Blob {
				name:  name.clone(),
				mime:  String::from(mime),
				bytes: Arc::from(b),
			})
		});
		pending.loaded(at, picture);
	});
	// SAFETY: takes a type identifier and a block of the type
	// `(NSData *, NSError *)`, which the provider copies; the returned
	// `NSProgress` is not needed.
	let _: *mut AnyObject = unsafe {
		msg_send![provider, loadDataRepresentationForTypeIdentifier: &*ns(uti), completionHandler: &*handler]
	};
}

/// Copies `provider`'s video to the app's storage as item `at` of
/// `pending`.
fn load_video(provider: &AnyObject, at: usize, pending: Arc<Pending>) {
	// Request ids start over with each launch; the time tells them apart.
	let now = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap_or_default();
	let pick = format!("{:015}-{}", now.as_millis(), pending.id.0);
	let handler = RcBlock::new(move |url: *mut NSURL, _error: *mut NSError| {
		// SAFETY: the provider hands a valid `NSURL` or nil, alive for the
		// block's run, as is the file there.
		let lent = unsafe { url.as_ref() }.and_then(NSURL::to_file_path);
		let kept = lent
			.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
			.and_then(|file| inbox::keep(&pick, at, &file));
		if let Err(error) = &kept {
			tracing::warn!(at, %error, "a chosen video didn't load");
		}
		pending.loaded(at, kept.ok().map(Picked::Video));
	});
	// SAFETY: takes a type identifier and a block of the type
	// `(NSURL *, NSError *)`, which the provider copies; the returned
	// `NSProgress` is not needed.
	let _: *mut AnyObject = unsafe {
		msg_send![provider, loadFileRepresentationForTypeIdentifier: &*ns(MOVIE), completionHandler: &*handler]
	};
}

/// Answers request `id` with `files` and `blobs` on the main thread, from
/// any thread (the camera's too, [`super::capture`]).
pub(super) fn dispatch(
	id: DialogId,
	target: Arc<MainThreadBound<Retained<StencilView>>>,
	files: Vec<PathBuf>,
	blobs: Vec<Blob>,
) {
	DispatchQueue::main().exec_async(move || {
		if let Some(mtm) = MainThreadMarker::new() {
			answer(id, target.get(mtm), files, blobs);
		}
	});
}

/// Delivers `files` and `blobs` to `view` as request `id`'s answer.
fn answer(id: DialogId, view: &StencilView, files: Vec<PathBuf>, blobs: Vec<Blob>) {
	tracing::debug!(id = id.0, pictures = blobs.len(), videos = files.len(), "photos answered");
	view.dispatch(Event::Dialog { id, result: DialogResult::Open { files, blobs } });
}
