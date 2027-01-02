//! System notifications through `UNUserNotificationCenter`.
//!
//! Only bundled apps may use the center (an unbundled `cargo run` binary
//! crashes in it), so everything here first checks for a bundle identifier.
//! The first post asks for permission (alert and sound); each post waits for
//! that answer, posting only when allowed, and once permission is known to
//! be denied posts fail right away. Actions become one category per distinct
//! set of buttons, registered together; the app's ids for them go with each
//! notification ([`ACTIONS`]), so they may differ every time without a
//! category for each. On macOS clicks reach the window that
//! posted the notification, which removes its notifications when it closes;
//! clicks that relaunch a quit app are not routed (no window posted them).
//! On iOS every click reaches the app's one window, whoever posted the
//! notification: this process, an earlier one, or the system for a remote
//! push (reported under the id in its payload, which is also its APNs
//! collapse id), including the click that launches the app, for which the
//! delegate is installed at launch (`launched`). What came by push is not
//! the app's own word, so a click on it never carries an action, whatever
//! buttons it showed.
//!
//! The button [`NotificationAction::OPEN`] brings the app to the front, as a
//! click does. Any other leaves an iOS app behind, and the system takes the
//! notification down: one this process did not post, whose press nothing can
//! answer, is put back without buttons ([`put_back`]).

use std::{
	cell::RefCell,
	ptr,
	sync::atomic::{AtomicBool, Ordering},
};

use block2::{DynBlock, RcBlock};
use dispatch2::{DispatchQueue, MainThreadBound};
use objc2::{
	AnyThread, define_class, msg_send,
	rc::{Retained, Weak},
	runtime::{AnyObject, Bool, ProtocolObject},
};
use objc2_foundation::{
	MainThreadMarker, NSArray, NSDictionary, NSError, NSObject, NSObjectProtocol, NSSet, NSString,
};
use objc2_user_notifications::{
	UNAuthorizationOptions, UNMutableNotificationContent, UNNotification, UNNotificationAction,
	UNNotificationActionOptions, UNNotificationCategory, UNNotificationCategoryOptions,
	UNNotificationDefaultActionIdentifier, UNNotificationDismissActionIdentifier,
	UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
	UNNotificationSound, UNPushNotificationTrigger, UNUserNotificationCenter,
	UNUserNotificationCenterDelegate,
};
use parking_lot::Mutex;

use super::{
	posted::{self, Posted},
	view::StencilView,
};
use crate::{Event, HostError, Notification, NotificationAction, dispatch::Post as _};

/// The last authorization answer was a refusal.
static DENIED: AtomicBool = AtomicBool::new(false);

/// The key in a notification's `userInfo` of its buttons' ids
/// ([`NotificationAction::id`]), in order: the category names each by its
/// place there.
const ACTIONS: &str = "stencil.actions";

/// The key in a notification's `userInfo` of its post's name ([`Posted`]).
const POST: &str = "stencil.post";

/// This process, told from every earlier one by when it first posted or heard
/// a press.
static PROCESS: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
	let since = std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map_or(0, |since| since.as_nanos());
	format!("{}.{since}", std::process::id())
});

/// Main-thread notification state, created by the first post.
struct State {
	/// The center's delegate, kept alive here (the center holds it weakly).
	#[expect(dead_code, reason = "only owned, never read")]
	delegate:   Retained<NotificationDelegate>,
	/// The registered category of each distinct set of buttons.
	categories: Vec<Retained<UNNotificationCategory>>,
	/// The window that posted each notification still shown or pending.
	posted:     Posted<Weak<StencilView>>,
}

thread_local! {
	/// Notification state of the main thread (the only one using it).
	static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

define_class!(
	// SAFETY:
	// - NSObject has no subclassing requirements.
	// - `NotificationDelegate` has no ivars and does not implement `Drop`; the
	//   center may call it on any thread.
	#[unsafe(super(NSObject))]
	struct NotificationDelegate;

	// SAFETY: `NSObjectProtocol` has no safety requirements.
	unsafe impl NSObjectProtocol for NotificationDelegate {}

	// SAFETY: the method signatures match `UNUserNotificationCenterDelegate`.
	unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
		/// Shows notifications while the app is frontmost too, but on iOS
		/// only lists one a host pushed about what the app shows itself.
		#[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
		fn will_present(
			&self,
			_center: &UNUserNotificationCenter,
			notification: &UNNotification,
			handler: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
		) {
			// Nothing is pushed to a Mac app.
			#[cfg(target_os = "macos")]
			let _ = notification;
			#[cfg(target_os = "ios")]
			if super::push::watched(&notification.request().content().userInfo()) {
				handler.call((UNNotificationPresentationOptions::List,));
				return;
			}
			handler.call((UNNotificationPresentationOptions::Banner
				| UNNotificationPresentationOptions::List
				| UNNotificationPresentationOptions::Sound,));
		}

		/// Routes a click (on the notification or an action) to its window.
		#[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
		fn did_receive(
			&self,
			_center: &UNUserNotificationCenter,
			response: &UNNotificationResponse,
			handler: &DynBlock<dyn Fn()>,
		) {
			let chosen = response.actionIdentifier();
			// SAFETY: immutable UserNotifications constants.
			let (default, dismiss) = unsafe {
				(UNNotificationDefaultActionIdentifier, UNNotificationDismissActionIdentifier)
			};
			if &*chosen != dismiss {
				let request = response.notification().request();
				// Whoever can push to the app chooses a pushed notification's
				// category, identifier and payload: a button on one counts as
				// a plain click, or it could answer a prompt the app never
				// showed.
				let pushed = request.trigger().is_some_and(|trigger| {
					trigger
						.downcast_ref::<UNPushNotificationTrigger>()
						.is_some()
				});
				let id = Some(request.identifier().to_string());
				// And it is known only by the id in its payload, one of its
				// grant's (its identifier too when APNs delivered it under
				// that collapse id): a click on any other reports nothing.
				#[cfg(target_os = "ios")]
				let id = if pushed {
					super::push::pushed_id(&request.content().userInfo())
				} else {
					id
				};
				let action = if pushed || &*chosen == default {
					None
				} else {
					action_id(&request.content().userInfo(), &chosen)
				};
				#[cfg(target_os = "ios")]
				if !pushed && &*chosen != default && action.as_deref() != Some(NotificationAction::OPEN)
				{
					put_back(&request);
				}
				if let Some(id) = id {
					let post = post_name(&request.content().userInfo()).filter(|_| !pushed);
					DispatchQueue::main().post(move || clicked(id, post.as_deref(), action));
				}
			}
			handler.call(());
		}
	}
);

impl NotificationDelegate {
	/// A new delegate.
	fn new() -> Retained<Self> {
		let this = Self::alloc().set_ivars(());
		// SAFETY: `NSObject`'s designated initializer.
		unsafe { msg_send![super(this), init] }
	}
}

/// Posts `notification` from `view`'s window (replacing one with its id).
pub fn notify(view: &StencilView, notification: &Notification) -> Result<(), HostError> {
	let center = center().ok_or(HostError::Unsupported)?;
	if DENIED.load(Ordering::Relaxed) {
		// Refresh the answer, so enabling notifications later takes effect.
		authorize(&center, None);
		return Err(HostError::Failed(stencil_i18n::tr!("notification.mac_blocked").into_owned()));
	}
	let content = UNMutableNotificationContent::new();
	content.setTitle(&NSString::from_str(&notification.title));
	if let Some(subtitle) = &notification.subtitle {
		content.setSubtitle(&NSString::from_str(subtitle));
	}
	content.setBody(&NSString::from_str(&notification.body));
	if !notification.silent {
		content.setSound(Some(&UNNotificationSound::defaultSound()));
	}
	let (post, request) = STATE.with_borrow_mut(|state| {
		let state = state.get_or_insert_with(|| install(&center));
		let post = state
			.posted
			.post(&notification.id, Weak::from(view), &PROCESS);
		let name = NSString::from_str(&post);
		let name: &AnyObject = &name;
		let mut info = NSDictionary::from_slices(&[&*NSString::from_str(POST)], &[name]);
		if !notification.actions.is_empty() {
			content.setCategoryIdentifier(&category(state, &center, &notification.actions));
			let ids: Vec<_> = notification
				.actions
				.iter()
				.map(|action| NSString::from_str(&action.id))
				.collect();
			let ids = NSArray::from_retained_slice(&ids);
			let ids: &AnyObject = &ids;
			info = NSDictionary::from_slices(
				&[&*NSString::from_str(POST), &*NSString::from_str(ACTIONS)],
				&[name, ids],
			);
		}
		// SAFETY: string keys to a string and an array of strings, all
		// property-list values, as `userInfo` expects.
		unsafe { content.setUserInfo(info.cast_unchecked()) };
		let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
			&NSString::from_str(&notification.id),
			&content,
			None,
		);
		(post, request)
	});
	authorize(&center, Some((notification.id.clone(), post, request)));
	Ok(())
}

/// Asks for permission to post without posting anything: an iOS app's first
/// notification may be due while it is in the background, where the system
/// would not show the alert.
#[cfg(target_os = "ios")]
pub fn request_permission() {
	if let Some(center) = center() {
		authorize(&center, None);
	}
}

/// Installs the delegate as the app launches: the system hands the click
/// that launched the app only to a delegate set before launching finishes.
#[cfg(target_os = "ios")]
pub fn launched() {
	if let Some(center) = center() {
		STATE.with_borrow_mut(|state| {
			state.get_or_insert_with(|| install(&center));
		});
	}
}

/// Removes the notification `id`, shown or pending.
pub fn remove(id: &str) {
	if !bundled() {
		return;
	}
	STATE.with_borrow_mut(|state| {
		if let Some(state) = state {
			state.posted.remove(id);
		}
	});
	withdraw(&[NSString::from_str(id)]);
}

/// Removes the notifications `view`'s window posted (it is closing).
pub fn window_closed(view: &StencilView) {
	let ids: Vec<_> = STATE.with_borrow_mut(|state| {
		let Some(state) = state else {
			return Vec::new();
		};
		state
			.posted
			.remove_of(|poster| poster.load().is_none_or(|poster| ptr::eq(&*poster, view)))
			.iter()
			.map(|id| NSString::from_str(id))
			.collect()
	});
	if !ids.is_empty() {
		withdraw(&ids);
	}
}

/// Whether the app runs from a bundle (the center needs one).
fn bundled() -> bool {
	super::main_bundle().is_some_and(|bundle| bundle.bundleIdentifier().is_some())
}

/// The notification center, or `None` for an unbundled app.
fn center() -> Option<Retained<UNUserNotificationCenter>> {
	bundled().then(UNUserNotificationCenter::currentNotificationCenter)
}

/// Fresh state: installs the delegate on `center`.
fn install(center: &UNUserNotificationCenter) -> State {
	let delegate = NotificationDelegate::new();
	center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
	State { delegate, categories: Vec::new(), posted: Posted::new() }
}

/// The app's id for the button the category names `chosen`, as the
/// notification with `info` carries it ([`ACTIONS`]).
fn action_id(info: &NSDictionary, chosen: &NSString) -> Option<String> {
	let at: usize = chosen.to_string().parse().ok()?;
	let key = NSString::from_str(ACTIONS);
	let key: &AnyObject = &key;
	let ids = info.objectForKey(key)?;
	let id = ids.downcast_ref::<NSArray>()?.iter().nth(at)?;
	Some(id.downcast_ref::<NSString>()?.to_string())
}

/// The name of the post whose notification has `info` ([`POST`]).
fn post_name(info: &NSDictionary) -> Option<String> {
	let key = NSString::from_str(POST);
	let key: &AnyObject = &key;
	Some(
		info
			.objectForKey(key)?
			.downcast_ref::<NSString>()?
			.to_string(),
	)
}

/// Shows the notification of `request` again, silent and without buttons,
/// unless this process posted it or a newer one under its id: a pressed button
/// took it down, and only a click on it can still open the app on what it says.
#[cfg(target_os = "ios")]
fn put_back(request: &UNNotificationRequest) {
	let content = request.content();
	if post_name(&content.userInfo()).is_some_and(|post| posted::process(&post) == *PROCESS) {
		return;
	}
	let id = request.identifier().to_string();
	let [title, subtitle, body] =
		[content.title(), content.subtitle(), content.body()].map(|text| text.to_string());
	DispatchQueue::main().post(move || {
		let newer =
			STATE.with_borrow(|state| state.as_ref().is_some_and(|state| state.posted.has(&id)));
		if newer {
			return;
		}
		let again = UNMutableNotificationContent::new();
		again.setTitle(&NSString::from_str(&title));
		again.setSubtitle(&NSString::from_str(&subtitle));
		again.setBody(&NSString::from_str(&body));
		let again = UNNotificationRequest::requestWithIdentifier_content_trigger(
			&NSString::from_str(&id),
			&again,
			None,
		);
		UNUserNotificationCenter::currentNotificationCenter()
			.addNotificationRequest_withCompletionHandler(&again, None);
	});
}

/// The identifier of the category offering `actions`, registering a new
/// category (with every earlier one) for new buttons.
///
/// It spells the buttons out, so what an earlier process posted never shows
/// another's.
fn category(
	state: &mut State,
	center: &UNUserNotificationCenter,
	actions: &[NotificationAction],
) -> Retained<NSString> {
	let set: Vec<_> = actions
		.iter()
		.map(|action| (&action.label, action.unlock, action.id == NotificationAction::OPEN))
		.collect();
	let identifier = NSString::from_str(&format!("{ACTIONS}.{set:?}"));
	if state
		.categories
		.iter()
		.any(|category| category.identifier() == identifier)
	{
		return identifier;
	}
	let buttons: Vec<_> = actions
		.iter()
		.enumerate()
		.map(|(at, action)| {
			UNNotificationAction::actionWithIdentifier_title_options(
				&NSString::from_str(&at.to_string()),
				&NSString::from_str(&action.label),
				if action.id == NotificationAction::OPEN {
					UNNotificationActionOptions::Foreground
				} else if action.unlock {
					UNNotificationActionOptions::AuthenticationRequired
				} else {
					UNNotificationActionOptions::empty()
				},
			)
		})
		.collect();
	let category = UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
		&identifier,
		&NSArray::from_retained_slice(&buttons),
		&NSArray::new(),
		UNNotificationCategoryOptions::empty(),
	);
	state.categories.push(category);
	center.setNotificationCategories(&NSSet::from_retained_slice(&state.categories));
	identifier
}

/// Asks for permission (the system prompts only the first time) and records
/// the answer; then, on the main thread, posts `request` (its id and its post's
/// name first) if allowed and still the newest under its id, or forgets it.
fn authorize(
	center: &UNUserNotificationCenter,
	request: Option<(String, String, Retained<UNNotificationRequest>)>,
) {
	let request = request
		.zip(MainThreadMarker::new())
		.map(|(request, mtm)| MainThreadBound::new(request, mtm));
	let held = Mutex::new(request);
	let handler = RcBlock::new(move |granted: Bool, error: *mut NSError| {
		let granted = granted.as_bool();
		// SAFETY: the handler receives nil or a valid NSError.
		if let Some(error) = unsafe { error.as_ref() } {
			tracing::warn!(
				error = %error.localizedDescription(),
				"notification authorization failed"
			);
		} else if !granted {
			tracing::debug!("notification authorization denied");
		}
		DENIED.store(!granted, Ordering::Relaxed);
		let Some(request) = held.lock().take() else {
			return;
		};
		DispatchQueue::main().post(move || {
			let Some(mtm) = MainThreadMarker::new() else {
				return;
			};
			let (id, post, request) = request.into_inner(mtm);
			let wanted = STATE.with_borrow_mut(|state| {
				let posted = &mut state.as_mut()?.posted;
				let newest = posted.is_newest(&id, &post);
				if newest && !granted {
					posted.remove(&id);
				}
				Some(newest && granted)
			});
			if wanted == Some(true) {
				let posted = RcBlock::new(|error: *mut NSError| {
					// SAFETY: the handler receives nil or a valid NSError.
					if let Some(error) = unsafe { error.as_ref() } {
						tracing::warn!(
							error = %error.localizedDescription(),
							"cannot post the notification"
						);
					}
				});
				UNUserNotificationCenter::currentNotificationCenter()
					.addNotificationRequest_withCompletionHandler(&request, Some(&posted));
			}
		});
	});
	center.requestAuthorizationWithOptions_completionHandler(
		UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
		&handler,
	);
}

/// Removes the notifications `ids` from Notification Center and the pending
/// queue.
fn withdraw(ids: &[Retained<NSString>]) {
	let center = UNUserNotificationCenter::currentNotificationCenter();
	let ids = NSArray::from_retained_slice(ids);
	center.removeDeliveredNotificationsWithIdentifiers(&ids);
	center.removePendingNotificationRequestsWithIdentifiers(&ids);
}

/// Delivers a click on post `post` of notification `id` to the window that
/// posts under it.
#[cfg(target_os = "macos")]
fn clicked(id: String, post: Option<&str>, action: Option<String>) {
	let poster = STATE.with_borrow_mut(|state| state.as_mut()?.posted.clicked(&id, post));
	if let Some(view) = poster.and_then(|poster| poster.load()) {
		view.dispatch(Event::NotificationClicked { id, action });
	}
}

/// Delivers a click on post `post` of notification `id` to the app, once its
/// window exists.
#[cfg(target_os = "ios")]
fn clicked(id: String, post: Option<&str>, action: Option<String>) {
	STATE.with_borrow_mut(|state| {
		if let Some(state) = state {
			state.posted.clicked(&id, post);
		}
	});
	super::app::deliver(Event::NotificationClicked { id, action });
}
