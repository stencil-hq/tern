//! Taking a picture (`UIImagePickerController` over the camera): an
//! [`OpenDialog`] asking for [`PickSource::Camera`](crate::PickSource::Camera)
//! shows the system's camera, and the picture taken answers as
//! [`DialogResult::Open`](crate::DialogResult::Open)'s one blob, a JPEG
//! with its pixels upright (the camera's own lie as the sensor does, their
//! rotation a tag not every program reads). A device without a camera (the
//! simulator) shows the Photos picker instead.

use std::{cell::RefCell, sync::Arc};

use block2::RcBlock;
use dispatch2::MainThreadBound;
use objc2::{
	DefinedClass, MainThreadOnly, Message, define_class, extern_protocol, msg_send,
	rc::{Allocated, Retained, autoreleasepool},
	runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol},
};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
use objc2_foundation::{NSData, NSDictionary, NSString};
use stencil_thread::Qos;

use super::{
	app::StencilViewController, photos, uikit::UIImagePickerControllerOriginalImage,
	view::StencilView,
};
use crate::{Blob, DialogId, OpenDialog};

/// `UIImagePickerControllerSourceTypeCamera`.
const SOURCE_CAMERA: isize = 1;
/// `UIModalPresentationFullScreen`: the camera covers the window.
const PRESENT_FULL_SCREEN: isize = 0;
/// The JPEG's quality: what Android's pickers and the Photos picker's
/// compatible pictures come at.
const QUALITY: CGFloat = 0.9;

extern_protocol!(
	/// `UIImagePickerControllerDelegate`.
	unsafe trait UIImagePickerControllerDelegate: NSObjectProtocol {}
);

extern_protocol!(
	/// `UINavigationControllerDelegate`, which the picker's delegate also
	/// conforms to.
	unsafe trait UINavigationControllerDelegate: NSObjectProtocol {}
);

/// Instance variables of [`CaptureDelegate`].
pub struct CaptureIvars {
	/// The request's id.
	id:     DialogId,
	/// The view the answer goes to.
	target: Arc<MainThreadBound<Retained<StencilView>>>,
}

thread_local! {
	/// The delegates of the cameras shown (UIKit holds them weakly).
	static CAMERAS: RefCell<Vec<Retained<CaptureDelegate>>> = const { RefCell::new(Vec::new()) };
}

/// The picture taken, on its way to the thread that encodes it.
struct Shot(Retained<AnyObject>);

// SAFETY: a `UIImage` is immutable and documented safe to use from any
// thread; the encoding thread only reads its size and draws it.
unsafe impl Send for Shot {}

define_class!(
	// SAFETY:
	// - NSObject has no subclassing requirements.
	// - `CaptureDelegate` does not implement `Drop`.
	#[unsafe(super(NSObject))]
	#[thread_kind = MainThreadOnly]
	#[ivars = CaptureIvars]
	struct CaptureDelegate;

	// SAFETY: `NSObjectProtocol` has no safety requirements.
	unsafe impl NSObjectProtocol for CaptureDelegate {}

	// SAFETY: the signatures match `UIImagePickerControllerDelegate`'s
	// optional methods.
	unsafe impl UIImagePickerControllerDelegate for CaptureDelegate {
		#[unsafe(method(imagePickerController:didFinishPickingMediaWithInfo:))]
		fn did_finish(&self, picker: &AnyObject, info: &NSDictionary<NSString, AnyObject>) {
			// SAFETY: an immutable UIKit key constant; under it the picker
			// keeps the `UIImage` taken.
			let image = info.objectForKey(unsafe { UIImagePickerControllerOriginalImage });
			self.finish(picker, image);
		}

		#[unsafe(method(imagePickerControllerDidCancel:))]
		fn did_cancel(&self, picker: &AnyObject) {
			self.finish(picker, None);
		}
	}

	// SAFETY: every `UINavigationControllerDelegate` method is optional.
	unsafe impl UINavigationControllerDelegate for CaptureDelegate {}
);

impl CaptureDelegate {
	/// Puts the camera away and answers the request: with `image` (the
	/// `UIImage` taken) encoded off the main thread, or with nothing.
	fn finish(&self, picker: &AnyObject, image: Option<Retained<AnyObject>>) {
		// SAFETY: the picker is a view controller this app presented.
		let _: () = unsafe {
			msg_send![picker, dismissViewControllerAnimated: true, completion: std::ptr::null::<AnyObject>()]
		};
		let id = self.ivars().id;
		let target = Arc::clone(&self.ivars().target);
		CAMERAS.with_borrow_mut(|cameras| cameras.retain(|c| c.ivars().id != id));
		let Some(image) = image else {
			photos::dispatch(id, target, Vec::new(), Vec::new());
			return;
		};
		let shot = Shot(image);
		stencil_thread::pool(Qos::User).spawn(move || {
			let shot = shot;
			let jpeg = autoreleasepool(|_| upright_jpeg(&shot.0));
			if jpeg.is_none() {
				tracing::warn!(id = id.0, "the picture taken didn't encode");
			}
			let blobs = jpeg
				.map(|bytes| Blob {
					name:  stencil_i18n::tr!("dialog.camera_photo").into_owned(),
					mime:  String::from(stencil_filetype::mime::IMAGE_JPEG),
					bytes: Arc::from(bytes),
				})
				.into_iter()
				.collect();
			photos::dispatch(id, target, Vec::new(), blobs);
		});
	}
}

/// Shows the camera for `dialog`; the answer arrives once the picture
/// taken is encoded. Without a camera, the Photos picker
/// ([`photos::open`]).
pub fn open(
	view: &StencilView,
	controller: &StencilViewController,
	dialog: &OpenDialog,
) -> DialogId {
	let Some(class) = AnyClass::get(c"UIImagePickerController") else {
		return photos::open(view, controller, dialog);
	};
	// SAFETY: a class method taking a `UIImagePickerControllerSourceType`
	// (`NSInteger`) and answering a BOOL.
	let available: bool = unsafe { msg_send![class, isSourceTypeAvailable: SOURCE_CAMERA] };
	if !available {
		tracing::debug!("no camera: the photos picker instead");
		return photos::open(view, controller, dialog);
	}
	let id = DialogId::next();
	let mtm = view.mtm();
	let ivars = CaptureIvars { id, target: Arc::new(MainThreadBound::new(view.retain(), mtm)) };
	let this = CaptureDelegate::alloc(mtm).set_ivars(ivars);
	// SAFETY: `NSObject`'s designated initializer.
	let delegate: Retained<CaptureDelegate> = unsafe { msg_send![super(this), init] };
	CAMERAS.with_borrow_mut(|cameras| cameras.push(delegate.clone()));
	tracing::debug!(id = id.0, "camera shown");
	// SAFETY: on the main thread: the picker's initializer and setters with
	// the types they take (a source type the device has, a modal
	// presentation style, a delegate kept in `CAMERAS` until it answers);
	// presenting a fresh controller from the window's root.
	unsafe {
		let picker: Allocated<AnyObject> = msg_send![class, alloc];
		let picker: Retained<AnyObject> = msg_send![picker, init];
		let _: () = msg_send![&*picker, setSourceType: SOURCE_CAMERA];
		let _: () = msg_send![&*picker, setModalPresentationStyle: PRESENT_FULL_SCREEN];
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

/// `image` (a `UIImage`) as JPEG data, drawn as it shows: its pixels
/// upright, a pixel a point. `None` on a system without the renderer.
fn upright_jpeg(image: &AnyObject) -> Option<Vec<u8>> {
	let formats = AnyClass::get(c"UIGraphicsImageRendererFormat")?;
	let renderers = AnyClass::get(c"UIGraphicsImageRenderer")?;
	let image = image.retain();
	// SAFETY: `size` answers a `CGSize` (the picture's, as it shows);
	// `preferredFormat` a format whose setters take a `CGFloat` and a
	// `BOOL`; `initWithSize:format:` copies the format;
	// `JPEGDataWithCompressionQuality:actions:` takes a `CGFloat` and a
	// block taking the renderer's context, which it calls before it
	// returns, and answers the data. A renderer draws on any thread, and a
	// `UIImage` draws from any.
	unsafe {
		let size: CGSize = msg_send![&*image, size];
		let format: Retained<AnyObject> = msg_send![formats, preferredFormat];
		let _: () = msg_send![&*format, setScale: 1.0 as CGFloat];
		let _: () = msg_send![&*format, setOpaque: true];
		let renderer: Allocated<AnyObject> = msg_send![renderers, alloc];
		let renderer: Retained<AnyObject> = msg_send![renderer, initWithSize: size, format: &*format];
		let draw = RcBlock::new(move |_context: *mut AnyObject| {
			let _: () = msg_send![&*image, drawInRect: CGRect::new(CGPoint::new(0.0, 0.0), size)];
		});
		let data: Option<Retained<NSData>> =
			msg_send![&*renderer, JPEGDataWithCompressionQuality: QUALITY, actions: &*draw];
		data.map(|data| data.to_vec())
	}
}
