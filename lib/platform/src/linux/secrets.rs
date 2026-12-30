//! Secure storage in the Secret Service (GNOME Keyring, `KWallet`), spoken
//! to directly over the D-Bus session bus: items with the attributes
//! `service` and `account`, labeled with the service, created in the
//! default keyring. The secrets travel over the user's own bus socket in a
//! `plain` session, opened once per process (again after a failed call: a
//! restarted keyring daemon forgets it).
//!
//! Secrets are stored as text, hex-encoded behind [`MARKER`], as earlier
//! versions stored them through libsecret's `secret-tool`; an item without
//! the marker, stored by something else, is returned as its raw bytes.
//!
//! A locked item, or the default keyring when storing, is unlocked through
//! the service's prompt (the keyring's password dialog), which may take
//! [`PROMPT_TIMEOUT`]; dismissed or left unanswered, the call is
//! [`HostError::Locked`]: the item exists.
//!
//! A call the service does not answer within [`TIMEOUT`] fails, and so does
//! every later call in the process without making it: an activatable Secret
//! Service that never claims its bus name (`KWallet` with its Secret Service
//! API off, a crashing keyring daemon) otherwise holds every call for
//! D-Bus's 25-second timeout. No Secret Service on the bus fails at once.
//!
//! [`encrypt`] seals with AES-256-GCM under a random 32-byte key kept as the
//! secret of account [`KEY_ACCOUNT`] under the service (created by the
//! first [`encrypt`], cached for the process), in the macOS host's envelope:
//! [`VERSION`], a random 12-byte nonce, then the ciphertext and its 16-byte
//! tag; the version byte is authenticated as associated data.

use std::{
	collections::HashMap,
	future::{Future, poll_fn},
	num::NonZeroUsize,
	pin::Pin,
	sync::{
		LazyLock,
		atomic::{AtomicBool, Ordering},
	},
	time::Duration,
};

use aes_gcm::{
	Aes256Gcm, KeyInit,
	aead::{AeadInOut, inout::InOutBuf},
};
use futures_core::Stream as _;
use parking_lot::Mutex;
use stencil_encoding::hex;
use stencil_thread::{Builder, Qos};
use zbus::{
	Connection, DynamicType, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant,
	Variant, connection::Builder as BusBuilder, export::serde::Serialize, fdo,
	message::Type as MessageType, wire::DynamicDeserialize,
};

use crate::HostError;

/// The account under each service holding its [`encrypt`] key.
const KEY_ACCOUNT: &str = "safe-storage";
/// Prefix of the hex text this host stores.
const MARKER: &str = "stencil-hex:";
/// The first byte of every envelope [`encrypt`] produces.
const VERSION: u8 = 1;
/// AES-GCM nonce length.
const NONCE_LEN: usize = 12;
/// AES-GCM tag length.
const TAG_LEN: usize = 16;
/// Envelope bytes around the ciphertext: version, nonce and tag.
const OVERHEAD: usize = 1 + NONCE_LEN + TAG_LEN;
/// How long one call to the Secret Service may take: well past a
/// responsive service's answer, short of D-Bus's 25-second timeout an
/// unresponsive service costs per round trip.
const TIMEOUT: Duration = Duration::from_secs(15);
/// How long an unlock prompt may stay unanswered: time to notice it and
/// type the keyring's password.
const PROMPT_TIMEOUT: Duration = Duration::from_mins(2);

/// The Secret Service's bus name.
const SECRETS: &str = "org.freedesktop.secrets";
/// The service's object.
const SERVICE_PATH: &str = "/org/freedesktop/secrets";
/// The service's interface.
const SERVICE: &str = "org.freedesktop.Secret.Service";
/// A collection's (keyring's) interface.
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
/// An item's interface.
const ITEM: &str = "org.freedesktop.Secret.Item";
/// A prompt's interface.
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
/// The path the service answers for no object: no prompt needed, no
/// collection by that alias.
const NO_OBJECT: &str = "/";
/// The content type of what this host stores.
const CONTENT_TYPE: &str = stencil_filetype::mime::TEXT_PLAIN;
/// A call outlived [`TIMEOUT`]: the Secret Service does not answer, so
/// later calls fail at once.
static UNRESPONSIVE: AtomicBool = AtomicBool::new(false);

/// The connection to the Secret Service and its session, once opened;
/// dropped after a failed call.
static BUS: LazyLock<Mutex<Option<Bus>>> = LazyLock::new(Mutex::default);

/// A secret as the service sends it: the session, its parameters (none in
/// a `plain` session), the value and its content type.
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

/// An AES-256 key.
type Key = [u8; 32];

/// Keys of the services [`encrypt`] or [`decrypt`] used, so the store is
/// consulted once per service and process. Held across the lookup, so
/// concurrent first uses create one key.
static KEYS: LazyLock<Mutex<HashMap<String, Key>>> = LazyLock::new(Mutex::default);

/// The session bus's connection to the Secret Service and the session the
/// secrets travel in.
#[derive(Clone)]
struct Bus {
	/// The connection, which keeps the session open.
	conn:    Connection,
	/// The `plain` session.
	session: OwnedObjectPath,
}

impl Bus {
	/// Calls the service's `method` of `iface` on `path`; its reply.
	fn call<B, R>(&self, path: &str, iface: &str, method: &str, body: &B) -> Result<R, HostError>
	where
		B: Serialize + DynamicType,
		R: for<'d> DynamicDeserialize<'d>,
	{
		wait(
			self
				.conn
				.call_method(Some(SECRETS), path, Some(iface), method, body),
		)
		.and_then(|reply| reply.body().deserialize())
		.map_err(|error| Self::failed(method, &error))
	}

	/// [`Bus::call`] for a method that answers nothing.
	fn call_unit<B>(&self, path: &str, iface: &str, method: &str, body: &B) -> Result<(), HostError>
	where
		B: Serialize + DynamicType,
	{
		wait(
			self
				.conn
				.call_method(Some(SECRETS), path, Some(iface), method, body),
		)
		.map(drop)
		.map_err(|error| Self::failed(method, &error))
	}

	/// [`failure`] of `method`, dropping the connection so the next call
	/// opens a session again.
	fn failed(method: &str, error: &zbus::Error) -> HostError {
		let failure = failure(method, error);
		*BUS.lock() = None;
		failure
	}
}

/// Waits on the calling thread for `future`, a call or a wait on the bus.
/// The connection's own work (reading its socket, its timeouts) runs on the
/// I/O runtime it was built on, so this never blocks that runtime's thread.
fn wait<F: Future>(future: F) -> F::Output {
	pollster::block_on(future)
}

/// The next message of `stream`, waiting for it; `None` once the connection
/// closed.
fn next(stream: &mut MessageStream) -> Option<zbus::Result<Message>> {
	wait(poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)))
}

/// The Secret Service did not answer within [`TIMEOUT`].
fn unresponsive() -> HostError {
	HostError::Failed(stencil_i18n::tr!("secret_error.timeout", seconds = TIMEOUT.as_secs()))
}

/// What the Secret Service's failed `method` comes to: one it did not
/// answer marks it unresponsive.
fn failure(method: &str, error: &zbus::Error) -> HostError {
	if let zbus::Error::InputOutput(io) = error
		&& io.kind() == std::io::ErrorKind::TimedOut
	{
		tracing::warn!(method, timeout = ?TIMEOUT, "the Secret Service did not answer");
		UNRESPONSIVE.store(true, Ordering::Relaxed);
		return unresponsive();
	}
	if let zbus::Error::FDO(reply) = error
		&& let fdo::Error::ServiceUnknown(_) = **reply
	{
		tracing::debug!("no Secret Service on the session bus");
		return HostError::Failed(stencil_i18n::tr!("secret_error.no_service").into_owned());
	}
	if let zbus::Error::MethodError(name, ..) = error
		&& name.as_str() == "org.freedesktop.Secret.Error.IsLocked"
	{
		return HostError::Locked(stencil_i18n::tr!("secret_error.locked").into_owned());
	}
	tracing::warn!(method, %error, "the Secret Service failed");
	HostError::Failed(stencil_i18n::tr!(
		"secret_error.service_failed",
		method = method,
		error = error.to_string()
	))
}

/// The connection to the Secret Service, opening it and its session the
/// first time.
fn bus() -> Result<Bus, HostError> {
	if UNRESPONSIVE.load(Ordering::Relaxed) {
		tracing::debug!("skipping the Secret Service: it did not answer before");
		return Err(unresponsive());
	}
	let mut open = BUS.lock();
	if let Some(bus) = &*open {
		return Ok(bus.clone());
	}
	let _span = tracing::debug_span!("secret_service_open").entered();
	let conn = {
		// The connection's tasks and timers run on the shared I/O runtime.
		let _runtime = stencil_os::io(Qos::User).enter();
		wait(BusBuilder::session().method_timeout(TIMEOUT).build())
	}
	.map_err(|error| {
		tracing::warn!(%error, "cannot reach the session D-Bus");
		HostError::Failed(stencil_i18n::tr!("secret_error.dbus_failed", error = error.to_string()))
	})?;
	let plain = ("plain", Variant::from(""));
	let (_, session): (OwnedVariant, OwnedObjectPath) =
		wait(conn.call_method(Some(SECRETS), SERVICE_PATH, Some(SERVICE), "OpenSession", &plain))
			.and_then(|reply| reply.body().deserialize())
			.map_err(|error| failure("OpenSession", &error))?;
	let bus = Bus { conn, session };
	*open = Some(bus.clone());
	Ok(bus)
}

/// The items for `service` + `account`: the unlocked ones, then the locked.
fn search(
	bus: &Bus,
	service: &str,
	account: &str,
) -> Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>), HostError> {
	let attributes = HashMap::from([("service", service), ("account", account)]);
	search_attributes(bus, &attributes)
}

/// The items whose attributes include `attributes`: the unlocked ones, then
/// the locked.
fn search_attributes(
	bus: &Bus,
	attributes: &HashMap<&str, &str>,
) -> Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>), HostError> {
	bus.call(SERVICE_PATH, SERVICE, "SearchItems", &(attributes,))
}

/// The first item for `service` + `account`, unlocked (through the
/// service's prompt when its keyring is locked); `None` when there is none.
fn unlocked_item(
	bus: &Bus,
	service: &str,
	account: &str,
) -> Result<Option<OwnedObjectPath>, HostError> {
	let (unlocked, locked) = search(bus, service, account)?;
	if let Some(item) = unlocked.into_iter().next() {
		return Ok(Some(item));
	}
	let Some(item) = locked.into_iter().next() else {
		return Ok(None);
	};
	unlock(bus, std::slice::from_ref(&item))?;
	Ok(Some(item))
}

/// Unlocks `objects` (items or collections), through the service's prompt
/// when it asks for one.
fn unlock(bus: &Bus, objects: &[OwnedObjectPath]) -> Result<(), HostError> {
	let (_, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) =
		bus.call(SERVICE_PATH, SERVICE, "Unlock", &(objects,))?;
	prompt_through(bus, &prompt)
}

/// Shows the service's prompt `prompt` (none at [`NO_OBJECT`]) and waits
/// for its answer, at most [`PROMPT_TIMEOUT`].
fn prompt_through(bus: &Bus, prompt: &OwnedObjectPath) -> Result<(), HostError> {
	if prompt.as_str() == NO_OBJECT {
		return Ok(());
	}
	// Watched before it shows, so its answer is never missed.
	let watch = |error: zbus::Error| failure("Prompt", &error);
	let rule = MatchRule::builder()
		.msg_type(MessageType::Signal)
		.interface(PROMPT)
		.member("Completed")
		.path(prompt.as_str())
		.build()
		.map_err(watch)?;
	let mut completed =
		wait(MessageStream::for_match_rule(rule, &bus.conn, NonZeroUsize::new(8))).map_err(watch)?;
	let (tx, rx) = flume::bounded(1);
	Builder::new("stencil-secret-prompt", Qos::User)
		.spawn(move || {
			while let Some(message) = next(&mut completed) {
				let Ok(message) = message else {
					break;
				};
				if let Ok((dismissed, _)) = message.body().deserialize::<(bool, OwnedVariant)>() {
					let _ = tx.send(dismissed);
					break;
				}
			}
		})
		.map_err(|error| {
			tracing::warn!(%error, "cannot start the secret prompt thread");
			HostError::Failed(stencil_i18n::tr!(
				"secret_error.prompt_failed",
				error = error.to_string()
			))
		})?;
	bus.call_unit(prompt.as_str(), PROMPT, "Prompt", &("",))?;
	match rx.recv_timeout(PROMPT_TIMEOUT) {
		Ok(false) => Ok(()),
		Ok(true) => Err(HostError::Locked(stencil_i18n::tr!("secret_error.dismissed").into_owned())),
		Err(flume::RecvTimeoutError::Timeout) => {
			tracing::warn!(timeout = ?PROMPT_TIMEOUT, "the keyring's prompt went unanswered");
			// Takes the prompt down; its `Completed` ends the thread.
			let _ = bus.call_unit(prompt.as_str(), PROMPT, "Dismiss", &());
			Err(HostError::Locked(format!(
				"the keyring was not unlocked within {} s",
				PROMPT_TIMEOUT.as_secs()
			)))
		},
		Err(flume::RecvTimeoutError::Disconnected) => {
			Err(HostError::Failed(stencil_i18n::tr!("secret_error.disconnected").into_owned()))
		},
	}
}

/// The default keyring, created (through the service's prompt) when there
/// is none.
fn default_collection(bus: &Bus) -> Result<OwnedObjectPath, HostError> {
	let alias = || bus.call::<_, OwnedObjectPath>(SERVICE_PATH, SERVICE, "ReadAlias", &("default",));
	let collection = alias()?;
	if collection.as_str() != NO_OBJECT {
		return Ok(collection);
	}
	let properties = HashMap::from([(
		"org.freedesktop.Secret.Collection.Label",
		Variant::from("Default keyring"),
	)]);
	let (collection, prompt): (OwnedObjectPath, OwnedObjectPath) =
		bus.call(SERVICE_PATH, SERVICE, "CreateCollection", &(properties, "default"))?;
	if collection.as_str() != NO_OBJECT {
		return Ok(collection);
	}
	prompt_through(bus, &prompt)?;
	let collection = alias()?;
	if collection.as_str() == NO_OBJECT {
		return Err(HostError::Failed(
			stencil_i18n::tr!("secret_error.no_default_keyring").into_owned(),
		));
	}
	Ok(collection)
}

/// The secret stored for `service` + `account`, `None` when there is none.
pub fn get(service: &str, account: &str) -> Result<Option<Vec<u8>>, HostError> {
	let bus = bus()?;
	let Some(item) = unlocked_item(&bus, service, account)? else {
		return Ok(None);
	};
	let (_, _, stored, _): Secret = bus.call(item.as_str(), ITEM, "GetSecret", &(&bus.session,))?;
	Ok(Some(match stored.strip_prefix(MARKER.as_bytes()) {
		// Text stored by hand (`secret-tool store`) may end with a newline.
		Some(digits) => hex::decode(digits.trim_ascii()).ok_or_else(|| {
			HostError::Failed(stencil_i18n::tr!(
				"secret_error.corrupt",
				service = service,
				account = account
			))
		})?,
		None => stored,
	}))
}

/// The first secret of an item whose attributes include every attribute in
/// `attributes`, unlocked through the service's prompt when its keyring is
/// locked; `None` when there is none. The secret's bytes are returned as the
/// item holds them (not [`get`]'s Tern account format), for other apps'
/// keyring items such as Chrome's `Chrome Safe Storage`.
pub fn lookup(attributes: &[(&str, &str)]) -> Result<Option<Vec<u8>>, HostError> {
	let bus = bus()?;
	let attributes: HashMap<&str, &str> = attributes.iter().copied().collect();
	let (unlocked, locked) = search_attributes(&bus, &attributes)?;
	let item = if let Some(item) = unlocked.into_iter().next() {
		item
	} else if let Some(item) = locked.into_iter().next() {
		unlock(&bus, std::slice::from_ref(&item))?;
		item
	} else {
		return Ok(None);
	};
	let (_, _, stored, _): Secret = bus.call(item.as_str(), ITEM, "GetSecret", &(&bus.session,))?;
	Ok(Some(stored))
}

/// Stores `secret` for `service` + `account`, replacing any.
pub fn set(service: &str, account: &str, secret: &[u8]) -> Result<(), HostError> {
	let mut text = String::from(MARKER);
	hex::encode_into(secret, &mut text);
	let bus = bus()?;
	let value = (&bus.session, Vec::<u8>::new(), text.as_bytes(), CONTENT_TYPE);
	if let Some(item) = unlocked_item(&bus, service, account)? {
		return bus.call_unit(item.as_str(), ITEM, "SetSecret", &(value,));
	}
	let collection = default_collection(&bus)?;
	unlock(&bus, std::slice::from_ref(&collection))?;
	let attributes = HashMap::from([("service", service), ("account", account)]);
	let properties = HashMap::from([
		("org.freedesktop.Secret.Item.Label", Variant::from(service)),
		("org.freedesktop.Secret.Item.Attributes", Variant::from(attributes)),
	]);
	let (_, prompt): (OwnedObjectPath, OwnedObjectPath) =
		bus.call(collection.as_str(), COLLECTION, "CreateItem", &(properties, value, true))?;
	prompt_through(&bus, &prompt)
}

/// Deletes the secret for `service` + `account`; whether there was one.
pub fn delete(service: &str, account: &str) -> Result<bool, HostError> {
	let bus = bus()?;
	let (unlocked, locked) = search(&bus, service, account)?;
	if unlocked.is_empty() && locked.is_empty() {
		return Ok(false);
	}
	if !locked.is_empty() {
		unlock(&bus, &locked)?;
	}
	for item in unlocked.iter().chain(&locked) {
		let prompt: OwnedObjectPath = bus.call(item.as_str(), ITEM, "Delete", &())?;
		prompt_through(&bus, &prompt)?;
	}
	Ok(true)
}

/// `service`'s [`encrypt`] key, created when missing and `create`; `None`
/// when missing and not `create`.
fn key(service: &str, create: bool) -> Result<Option<Key>, HostError> {
	let mut keys = KEYS.lock();
	if let Some(key) = keys.get(service) {
		return Ok(Some(*key));
	}
	let key = match get(service, KEY_ACCOUNT)? {
		Some(stored) => Key::try_from(stored.as_slice()).map_err(|_| {
			HostError::Failed(stencil_i18n::tr!(
				"secret_error.corrupt_key",
				account = KEY_ACCOUNT,
				service = service
			))
		})?,
		None if create => {
			let mut key = Key::default();
			getrandom::fill(&mut key).map_err(|err| HostError::Failed(err.to_string()))?;
			set(service, KEY_ACCOUNT, &key)?;
			key
		},
		None => return Ok(None),
	};
	keys.insert(service.to_owned(), key);
	Ok(Some(key))
}

/// Encrypts `plain` with `service`'s key (created on first use).
pub fn encrypt(service: &str, plain: &[u8]) -> Result<Vec<u8>, HostError> {
	let key = key(service, true)?.ok_or_else(|| {
		HostError::Failed(stencil_i18n::tr!("secret_error.no_key", account = KEY_ACCOUNT))
	})?;
	let mut nonce = [0; NONCE_LEN];
	getrandom::fill(&mut nonce).map_err(|err| HostError::Failed(err.to_string()))?;
	let mut sealed = Vec::with_capacity(OVERHEAD + plain.len());
	sealed.push(VERSION);
	sealed.extend_from_slice(&nonce);
	sealed.extend_from_slice(plain);
	let tag = Aes256Gcm::new(&key.into())
		.encrypt_inout_detached(&nonce.into(), &[VERSION], (&mut sealed[1 + NONCE_LEN..]).into())
		.map_err(|_| {
			HostError::Failed(stencil_i18n::tr!("secret_error.message_too_long").into_owned())
		})?;
	sealed.extend_from_slice(&tag);
	Ok(sealed)
}

/// Decrypts what [`encrypt`] returned for `service`.
pub fn decrypt(service: &str, cipher: &[u8]) -> Result<Vec<u8>, HostError> {
	let foreign = || HostError::Failed(stencil_i18n::tr!("secret_error.foreign").into_owned());
	if cipher.len() < OVERHEAD || cipher[0] != VERSION {
		return Err(foreign());
	}
	let key = key(service, false)?.ok_or_else(foreign)?;
	let (&nonce, rest) = cipher[1..]
		.split_first_chunk::<NONCE_LEN>()
		.ok_or_else(foreign)?;
	let (body, &tag) = rest.split_last_chunk::<TAG_LEN>().ok_or_else(foreign)?;
	let mut plain = vec![0; body.len()];
	let buffer = InOutBuf::new(body, &mut plain).map_err(|_| foreign())?;
	Aes256Gcm::new(&key.into())
		.decrypt_inout_detached(&nonce.into(), &[VERSION], buffer, &tag.into())
		.map_err(|_| foreign())?;
	Ok(plain)
}
