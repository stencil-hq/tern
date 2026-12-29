//! Secure storage (Electron's `safeStorage`, plus the keychain access
//! `keytar` gives): secrets kept by the operating system per user, and
//! encryption with a key only this user's session can use.
//!
//! - macOS: the login keychain (generic passwords, `kSecClassGenericPassword`
//!   keyed by service + account). [`encrypt`] uses AES-256-GCM with a random
//!   key stored in the keychain under the service.
//! - iOS: the app's Keychain, the same generic passwords and envelope as macOS.
//! - Windows: Credential Manager (generic credentials, target
//!   `<service>/<account>`); [`encrypt`] uses DPAPI (`CryptProtectData`, bound
//!   to the user).
//! - Linux: the Secret Service (GNOME Keyring, `KWallet`) over the D-Bus
//!   session bus (items with `service` and `account` attributes); [`encrypt`]
//!   as on macOS, its key kept in the Secret Service; [`HostError::Failed`]
//!   without a Secret Service on the bus; a Secret Service that does not answer
//!   within 15 seconds fails that call and every later one in the process (an
//!   unlock prompt gets two minutes).
//! - The web: [`HostError::Unsupported`] (browsers offer no synchronous secret
//!   store).
//!
//! Every function is thread-safe and may block (the system can prompt for
//! the keychain password): call it from a worker thread. `service` is
//! usually the app id ([`app_identity`](crate::app_identity)).

use crate::HostError;
#[cfg(target_os = "android")]
use crate::android::secrets as imp;
#[cfg(target_os = "ios")]
use crate::ios::secrets as imp;
#[cfg(target_os = "linux")]
use crate::linux::secrets as imp;
#[cfg(target_os = "macos")]
use crate::mac::secrets as imp;
#[cfg(wasm)]
use crate::web::secrets as imp;
#[cfg(windows)]
use crate::win::secrets as imp;

/// The secret stored for `service` + `account`, `None` when there is none.
///
/// # Errors
/// [`HostError::Locked`]: the store holds it but is locked and was not
/// unlocked, or denied access; [`HostError::Failed`]: the store is
/// unavailable; [`HostError::Unsupported`]: the platform has none.
pub fn get(service: &str, account: &str) -> Result<Option<Vec<u8>>, HostError> {
	let _span = tracing::debug_span!("secret_get").entered();
	imp::get(service, account)
}

/// The first Secret Service item on Linux whose attributes include every
/// attribute in `attributes`, its secret as stored; `None` when there is
/// none.
///
/// Unlike [`get`], this reads other applications' items by their attributes
/// (for example Chrome's `application=chrome` item holding its cookie key).
/// Only Linux's Secret Service has attribute queries; other platforms have
/// no such lookup.
///
/// # Errors
/// A locked item the user did not unlock, or the store cannot be reached.
#[cfg(target_os = "linux")]
pub fn lookup(attributes: &[(&str, &str)]) -> Result<Option<Vec<u8>>, HostError> {
	let _span = tracing::debug_span!("secret_lookup").entered();
	imp::lookup(attributes)
}

/// Stores `secret` for `service` + `account`, replacing any.
///
/// # Errors
/// As [`get`], or the secret is too large for the store (Windows: 2560
/// bytes).
pub fn set(service: &str, account: &str, secret: &[u8]) -> Result<(), HostError> {
	let _span = tracing::debug_span!("secret_set", bytes = secret.len()).entered();
	imp::set(service, account, secret)
}

/// Deletes the secret for `service` + `account`; whether there was one.
///
/// # Errors
/// As [`get`].
pub fn delete(service: &str, account: &str) -> Result<bool, HostError> {
	let _span = tracing::debug_span!("secret_delete").entered();
	imp::delete(service, account)
}

/// Whether the store knows this executable by an identity that outlives a
/// rebuild, so access granted once holds.
///
/// Only macOS ties items to executables: its keychain trusts an ad-hoc
/// signed or unsigned executable (every `cargo build`) by its code hash, so
/// each rebuild asks the user again. A signed executable (Developer ID,
/// Apple Development) keeps its designated requirement across builds. True
/// everywhere else.
#[cfg_attr(
	not(target_os = "macos"),
	expect(
		clippy::missing_const_for_fn,
		reason = "the macOS body asks the keychain at run time; one signature for every host"
	)
)]
pub fn stable_identity() -> bool {
	#[cfg(target_os = "macos")]
	{
		imp::stable_identity()
	}
	#[cfg(not(target_os = "macos"))]
	{
		true
	}
}

/// Encrypts `plain` with `service`'s per-user key (created on first use).
///
/// # Errors
/// As [`get`].
pub fn encrypt(service: &str, plain: &[u8]) -> Result<Vec<u8>, HostError> {
	let _span = tracing::debug_span!("secret_encrypt", bytes = plain.len()).entered();
	imp::encrypt(service, plain)
}

/// Decrypts what [`encrypt`] returned for the same service and user.
///
/// # Errors
/// As [`get`], or `cipher` was not produced by [`encrypt`] for this
/// service and user (tampered, another user or machine).
pub fn decrypt(service: &str, cipher: &[u8]) -> Result<Vec<u8>, HostError> {
	let _span = tracing::debug_span!("secret_decrypt", bytes = cipher.len()).entered();
	imp::decrypt(service, cipher)
}
