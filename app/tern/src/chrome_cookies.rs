//! Chrome's cookies, read for a website data store ([`import`]).
//!
//! Settings › General › Browser's Import cookies from Chrome calls [`import`]
//! on a worker thread and sets the returned cookies in the chosen store
//! (`view::webdata`). Google Chrome and Chromium are read from the profile
//! each last used (`Local State`'s `profile.last_used`).
//!
//! Cookies are decrypted as Chromium's `OSCrypt` stores them: AES-128-CBC (IV:
//! 16 spaces) under PBKDF2-HMAC-SHA1 (`saltysalt`), one iteration with the
//! keyring's Chrome Safe Storage password on Linux, 1003 with the keychain's
//! on macOS; Chrome's database `meta.version` 24 and later prefix the
//! plaintext with `SHA256(host_key)`. Linux falls back to Chromium's basic
//! store password `peanuts` when the keyring has no Chrome Safe Storage item.
//!
//! What cannot be carried into a [`WebCookie`] (partitioned cookies, an
//! unknown encryption scheme, expired cookies, non-UTF-8 values) is counted
//! in [`Imported::skipped`].

use std::{
	fs,
	path::{Path, PathBuf},
	time::{SystemTime, UNIX_EPOCH},
};

use aes::{
	Aes128,
	cipher::{Array, BlockCipherDecrypt, KeyInit},
};
use hmac::{Hmac, Mac};
use rusqlite::{Connection, OpenFlags, OptionalExtension as _};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use stencil_webview::call::WebCookie;

/// The salt Chromium's `OSCrypt` derives its cookie key with.
const SALT: &[u8] = b"saltysalt";
/// The IV `OSCrypt` encrypts cookies with: 16 spaces.
const IV: [u8; 16] = [b' '; 16];
/// Seconds between Chrome's 1601-01-01 epoch (in microseconds) and Unix time.
const CHROME_EPOCH: f64 = 11_644_473_600.0;
/// PBKDF2 iterations on macOS.
#[cfg(target_os = "macos")]
const ITERATIONS: u32 = 1003;
/// PBKDF2 iterations on Linux.
#[cfg(target_os = "linux")]
const ITERATIONS: u32 = 1;

/// Why Chrome's cookies could not be read.
#[derive(Debug)]
pub enum Error {
	/// No Chrome or Chromium profile with a cookie database was found.
	NoChrome,
	/// The keyring or keychain holds no usable Chrome Safe Storage key.
	NoKey,
	/// Another failure, with a technical detail for the toast's second line.
	Failed(String),
}

/// The cookies read from Chrome, ready for a website data store.
pub struct Imported {
	/// The browser the cookies came from ("Google Chrome" or "Chromium").
	pub browser: &'static str,
	/// The cookies to set, in Chrome's order.
	pub cookies: Vec<WebCookie>,
	/// Cookies Chrome held that could not be carried over.
	pub skipped: usize,
}

/// Chrome or Chromium.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Brand {
	Chrome,
	Chromium,
}

impl Brand {
	/// What the toast calls it.
	const fn name(self) -> &'static str {
		match self {
			Self::Chrome => "Google Chrome",
			Self::Chromium => "Chromium",
		}
	}

	/// The Secret Service `application` attribute Chrome stores its key under.
	#[cfg(target_os = "linux")]
	const fn keyring_app(self) -> &'static str {
		match self {
			Self::Chrome => "chrome",
			Self::Chromium => "chromium",
		}
	}

	/// The keychain's service and account holding its key.
	#[cfg(target_os = "macos")]
	const fn keychain(self) -> (&'static str, &'static str) {
		match self {
			Self::Chrome => ("Chrome Safe Storage", "Chrome"),
			Self::Chromium => ("Chromium Safe Storage", "Chromium"),
		}
	}
}

/// A Chrome profile's cookie database.
#[derive(Debug)]
struct Located {
	/// The browser it belongs to.
	brand:   Brand,
	/// The profile directory's name (`Default`, `Profile 1`).
	profile: String,
	/// Its `Cookies` database.
	cookies: PathBuf,
}

/// Reads the cookies of the Chrome profile used last.
///
/// # Errors
/// When no profile with a cookie database exists, Chrome's key is
/// unavailable, or the database cannot be read.
pub fn import() -> Result<Imported, Error> {
	let located = locate().ok_or(Error::NoChrome)?;
	#[cfg(target_os = "linux")]
	let passwords = passwords(located.brand);
	#[cfg(target_os = "macos")]
	let passwords = passwords(located.brand)?;
	read(&located, &passwords, unix_now())
}

/// The most recently used Chrome or Chromium profile on this machine.
fn locate() -> Option<Located> {
	locate_in(&config_root())
}

/// The platform's application data directory (`~/.config` on Linux,
/// `~/Library/Application Support` on macOS).
fn config_root() -> PathBuf {
	#[cfg(target_os = "linux")]
	{
		std::env::var_os("XDG_CONFIG_HOME")
			.filter(|value| !value.is_empty())
			.map_or_else(|| crate::session::home_dir().join(".config"), PathBuf::from)
	}
	#[cfg(target_os = "macos")]
	{
		crate::session::home_dir().join("Library/Application Support")
	}
}

/// The cookie database of the most recently modified profile under `root`.
fn locate_in(root: &Path) -> Option<Located> {
	let mut best: Option<(SystemTime, Located)> = None;
	for (brand, dir) in installation_dirs(root) {
		for (profile, cookies) in profiles(&dir) {
			let modified = fs::metadata(&cookies)
				.and_then(|meta| meta.modified())
				.unwrap_or(UNIX_EPOCH);
			if best.as_ref().is_none_or(|(at, _)| modified > *at) {
				best = Some((modified, Located { brand, profile, cookies }));
			}
		}
	}
	best.map(|(_, located)| located)
}

/// Chrome's and Chromium's directories under the platform's config root.
#[cfg(target_os = "linux")]
fn installation_dirs(root: &Path) -> Vec<(Brand, PathBuf)> {
	vec![(Brand::Chrome, root.join("google-chrome")), (Brand::Chromium, root.join("chromium"))]
}

/// Chrome's and Chromium's directories under `Application Support`.
#[cfg(target_os = "macos")]
fn installation_dirs(root: &Path) -> Vec<(Brand, PathBuf)> {
	vec![(Brand::Chrome, root.join("Google/Chrome")), (Brand::Chromium, root.join("Chromium"))]
}

/// The profile directories under `chrome` holding a cookie database: the
/// profile Chrome used last when it has one, else every profile that does.
fn profiles(chrome: &Path) -> Vec<(String, PathBuf)> {
	if !chrome.is_dir() {
		return Vec::new();
	}
	let active = active_profile(chrome);
	if let Some(cookies) = cookies_path(&chrome.join(&active)) {
		return vec![(active, cookies)];
	}
	let mut found = Vec::new();
	let Ok(entries) = fs::read_dir(chrome) else {
		return found;
	};
	for entry in entries.flatten() {
		let path = entry.path();
		if !path.is_dir() {
			continue;
		}
		let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
			continue;
		};
		if name.starts_with('.') {
			continue;
		}
		if let Some(cookies) = cookies_path(&path) {
			found.push((name, cookies));
		}
	}
	found
}

/// The profile Chrome last used, from `Local State`: `Default` when absent
/// or malformed.
fn active_profile(chrome: &Path) -> String {
	let key = fs::read(chrome.join("Local State"))
		.ok()
		.and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
		.and_then(|state| {
			state
				.pointer("/profile/last_used")?
				.as_str()
				.map(str::to_owned)
		})
		.unwrap_or_default();
	let valid = !key.is_empty() && key != "." && key != ".." && !key.contains(['/', '\\']);
	if valid { key } else { String::from("Default") }
}

/// The cookie database in profile directory `profile`: `Network/Cookies`,
/// else `Cookies` (the newer when both exist).
fn cookies_path(profile: &Path) -> Option<PathBuf> {
	let network = profile.join("Network").join("Cookies");
	let legacy = profile.join("Cookies");
	match (network.is_file(), legacy.is_file()) {
		(true, true) => {
			let modified = |path: &Path| {
				fs::metadata(path)
					.and_then(|meta| meta.modified())
					.unwrap_or(UNIX_EPOCH)
			};
			Some(if modified(&network) >= modified(&legacy) {
				network
			} else {
				legacy
			})
		},
		(true, false) => Some(network),
		(false, true) => Some(legacy),
		(false, false) => None,
	}
}

/// The keyring or keychain passwords to try for `brand`, in order.
#[cfg(target_os = "linux")]
fn passwords(brand: Brand) -> Vec<Vec<u8>> {
	let application = brand.keyring_app();
	let current =
		[("application", application), ("xdg:schema", "chrome_libsecret_os_crypt_password_v2")];
	// Chromium's deprecated v1 schema has no `application` attribute.
	let legacy = [("xdg:schema", "chrome_libsecret_os_crypt_password")];
	let by_application = [("application", application)];
	let mut passwords: Vec<Vec<u8>> = Vec::new();
	for attributes in [&current[..], &legacy[..], &by_application[..]] {
		match stencil_platform::secrets::lookup(attributes) {
			Ok(Some(secret)) if !passwords.contains(&secret) => passwords.push(secret),
			Ok(_) => {},
			Err(error) => tracing::debug!(%error, "Chrome's keyring key is unavailable"),
		}
	}
	// Chrome's basic password store (`--password-store=basic`).
	passwords.push(b"peanuts".to_vec());
	passwords
}

/// The keychain passwords to try for `brand`, in order.
#[cfg(target_os = "macos")]
fn passwords(brand: Brand) -> Result<Vec<Vec<u8>>, Error> {
	let (service, account) = brand.keychain();
	match stencil_platform::secrets::get(service, account) {
		Ok(Some(secret)) => Ok(vec![secret]),
		Ok(None) | Err(_) => Err(Error::NoKey),
	}
}

/// The cookies of `located`'s database, decrypted with `passwords`.
fn read(located: &Located, passwords: &[Vec<u8>], now: f64) -> Result<Imported, Error> {
	let mut read =
		read_database(&located.cookies, passwords, ITERATIONS, now).map_err(Error::Failed)?;
	if read.attempted > 0 && read.decrypted == 0 {
		return Err(Error::NoKey);
	}
	tracing::debug!(
		browser = located.brand.name(),
		profile = %located.profile,
		cookies = read.cookies.len(),
		skipped = read.skipped,
		"Chrome cookies read"
	);
	Ok(Imported {
		browser: located.brand.name(),
		cookies: std::mem::take(&mut read.cookies),
		skipped: read.skipped,
	})
}

/// What [`read_database`] found: the cookies to set and how many encrypted
/// values were tried and read.
struct Read {
	/// The cookies to set.
	cookies:   Vec<WebCookie>,
	/// Cookies Chrome held that were not carried over.
	skipped:   usize,
	/// `v10`/`v11` values decryption was tried on.
	attempted: usize,
	/// Those that decrypted to a valid value.
	decrypted: usize,
}

/// The cookies of the SQLite database at `path`, decrypted with `passwords`
/// (each PBKDF2 key derived with `iterations`), without expired cookies.
fn read_database(
	path: &Path,
	passwords: &[Vec<u8>],
	iterations: u32,
	now: f64,
) -> Result<Read, String> {
	let keys: Vec<[u8; 16]> = passwords
		.iter()
		.map(|password| derive_key(password, iterations))
		.collect();
	let connection = Connection::open_with_flags(
		path,
		OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
	)
	.map_err(|error| error.to_string())?;
	let _ = connection.busy_timeout(std::time::Duration::from_secs(1));
	let version: i64 = connection
		.query_row("SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'version'", [], |row| {
			row.get(0)
		})
		.optional()
		.map_err(|error| error.to_string())?
		.unwrap_or(0);
	let partitioned = connection
		.prepare("SELECT name FROM pragma_table_info('cookies')")
		.map_err(|error| error.to_string())?
		.query_map([], |row| row.get::<_, String>(0))
		.map_err(|error| error.to_string())?
		.filter_map(Result::ok)
		.any(|name| name == "top_frame_site_key");
	let partition = if partitioned {
		"top_frame_site_key"
	} else {
		"''"
	};
	let sql = format!(
		"SELECT host_key, name, value, encrypted_value, path, expires_utc, has_expires, is_secure, \
		 is_httponly, samesite, {partition} FROM cookies"
	);
	let mut statement = connection
		.prepare(&sql)
		.map_err(|error| error.to_string())?;
	let mut rows = statement.query([]).map_err(|error| error.to_string())?;
	let mut read = Read { cookies: Vec::new(), skipped: 0, attempted: 0, decrypted: 0 };
	while let Some(row) = rows.next().map_err(|error| error.to_string())? {
		let host: String = row.get(0).map_err(|error| error.to_string())?;
		let name: String = row.get(1).map_err(|error| error.to_string())?;
		let value: String = row
			.get::<_, Option<String>>(2)
			.map_err(|error| error.to_string())?
			.unwrap_or_default();
		let encrypted: Vec<u8> = row
			.get::<_, Option<Vec<u8>>>(3)
			.map_err(|error| error.to_string())?
			.unwrap_or_default();
		let path: String = row
			.get::<_, Option<String>>(4)
			.map_err(|error| error.to_string())?
			.filter(|path| !path.is_empty())
			.unwrap_or_else(|| String::from("/"));
		let expires_utc: i64 = row
			.get::<_, Option<i64>>(5)
			.map_err(|error| error.to_string())?
			.unwrap_or(0);
		let has_expires: i64 = row
			.get::<_, Option<i64>>(6)
			.map_err(|error| error.to_string())?
			.unwrap_or(0);
		let secure: i64 = row
			.get::<_, Option<i64>>(7)
			.map_err(|error| error.to_string())?
			.unwrap_or(0);
		let http_only: i64 = row
			.get::<_, Option<i64>>(8)
			.map_err(|error| error.to_string())?
			.unwrap_or(0);
		let same_site: i64 = row
			.get::<_, Option<i64>>(9)
			.map_err(|error| error.to_string())?
			.unwrap_or(-1);
		let partition: String = row
			.get::<_, Option<String>>(10)
			.map_err(|error| error.to_string())?
			.unwrap_or_default();
		if !partition.is_empty() {
			read.skipped += 1;
			continue;
		}
		let expires = if has_expires != 0 && expires_utc > 0 {
			let at = chrome_time(expires_utc);
			if at <= now {
				read.skipped += 1;
				continue;
			}
			Some(at)
		} else {
			None
		};
		let value = if encrypted.is_empty() {
			value
		} else if encrypted.starts_with(b"v10") || encrypted.starts_with(b"v11") {
			read.attempted += 1;
			let Some(value) = keys
				.iter()
				.find_map(|key| decrypt(&encrypted, key, &host, version))
			else {
				read.skipped += 1;
				continue;
			};
			read.decrypted += 1;
			value
		} else {
			// App-bound or a scheme newer than this reader knows.
			read.skipped += 1;
			continue;
		};
		if host.is_empty() || name.is_empty() {
			read.skipped += 1;
			continue;
		}
		read.cookies.push(WebCookie {
			name,
			value,
			domain: host,
			path,
			expires,
			http_only: http_only != 0,
			secure: secure != 0,
			same_site: match same_site {
				0 => Some(String::from("None")),
				1 => Some(String::from("Lax")),
				2 => Some(String::from("Strict")),
				_ => None,
			},
		});
	}
	Ok(read)
}

/// `micros` (microseconds since Chrome's 1601 epoch) in Unix seconds.
fn chrome_time(micros: i64) -> f64 {
	micros as f64 / 1_000_000.0 - CHROME_EPOCH
}

/// Seconds since the Unix epoch.
fn unix_now() -> f64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_or(0.0, |time| time.as_secs_f64())
}

/// The `OSCrypt` key derived from `password` with `iterations` PBKDF2 rounds.
fn derive_key(password: &[u8], iterations: u32) -> [u8; 16] {
	let mut key = [0u8; 16];
	pbkdf2_sha1(password, SALT, iterations, &mut key);
	key
}

/// Derives key material with PBKDF2-HMAC-SHA1 (RFC 2898) into `out`.
fn pbkdf2_sha1(password: &[u8], salt: &[u8], iterations: u32, out: &mut [u8]) {
	type HmacSha1 = Hmac<Sha1>;
	for (block, chunk) in (1u32..).zip(out.chunks_mut(20)) {
		let mut mac = HmacSha1::new_from_slice(password).expect("HMAC accepts any key length");
		mac.update(salt);
		mac.update(&block.to_be_bytes());
		let mut u = [0u8; 20];
		u.copy_from_slice(&mac.finalize().into_bytes());
		let mut t = u;
		for _ in 1..iterations {
			let mut mac = HmacSha1::new_from_slice(password).expect("HMAC accepts any key length");
			mac.update(&u);
			u.copy_from_slice(&mac.finalize().into_bytes());
			for (acc, byte) in t.iter_mut().zip(u.iter()) {
				*acc ^= *byte;
			}
		}
		chunk.copy_from_slice(&t[..chunk.len()]);
	}
}

/// Decrypts an `OSCrypt` cookie value (`encrypted`, prefixed `v10`/`v11`) with
/// `key` for `host`, checking the SHA256 host prefix of database version 24
/// and later.
fn decrypt(encrypted: &[u8], key: &[u8; 16], host: &str, version: i64) -> Option<String> {
	if !(encrypted.starts_with(b"v10") || encrypted.starts_with(b"v11")) {
		return None;
	}
	let plain = aes_cbc_decrypt(key, &encrypted[3..])?;
	let payload = if version >= 24 {
		if plain.len() < 32 || plain[..32] != Sha256::digest(host.as_bytes())[..] {
			return None;
		}
		&plain[32..]
	} else {
		&plain[..]
	};
	String::from_utf8(payload.to_vec()).ok()
}

/// Decrypts `ciphertext` (a multiple of 16 bytes) with AES-128-CBC and the
/// `OSCrypt` IV, removing PKCS#7 padding; `None` when the padding is invalid.
fn aes_cbc_decrypt(key: &[u8; 16], ciphertext: &[u8]) -> Option<Vec<u8>> {
	if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
		return None;
	}
	let cipher = Aes128::new(&Array::from(*key));
	let mut out = ciphertext.to_vec();
	let mut previous = IV;
	for chunk in out.as_chunks_mut::<16>().0 {
		let saved = *chunk;
		let mut block = Array::from(saved);
		cipher.decrypt_block(&mut block);
		for ((dst, decrypted), &earlier) in chunk.iter_mut().zip(block.iter()).zip(previous.iter()) {
			*dst = decrypted ^ earlier;
		}
		previous = saved;
	}
	let pad = usize::from(*out.last()?);
	if pad == 0 || pad > 16 || !out[out.len() - pad..].iter().all(|&byte| byte == pad as u8) {
		return None;
	}
	out.truncate(out.len() - pad);
	Some(out)
}

#[cfg(test)]
mod tests {
	use aes::cipher::BlockCipherEncrypt;
	use tempfile::tempdir;

	use super::*;

	/// Encrypts `plain` as `OSCrypt` does, with `key` and PKCS#7 padding.
	fn encrypt(key: &[u8; 16], plain: &[u8]) -> Vec<u8> {
		let cipher = Aes128::new(&Array::from(*key));
		let pad = 16 - plain.len() % 16;
		let mut padded = plain.to_vec();
		padded.extend(std::iter::repeat_n(pad as u8, pad));
		let mut previous = IV;
		let mut out = Vec::with_capacity(padded.len());
		for chunk in padded.chunks(16) {
			let mut block = Array::from([0u8; 16]);
			for ((dst, &byte), &earlier) in block.iter_mut().zip(chunk).zip(previous.iter()) {
				*dst = byte ^ earlier;
			}
			cipher.encrypt_block(&mut block);
			out.extend_from_slice(&block);
			previous.copy_from_slice(&block);
		}
		out
	}

	/// A cookie database with Chrome's columns this reader selects.
	fn database(path: &Path, version: i64) -> Connection {
		let connection = Connection::open(path).expect("a database");
		connection
			.execute_batch(
				"CREATE TABLE meta (key TEXT NOT NULL UNIQUE, value TEXT NOT NULL);
				 CREATE TABLE cookies (
					host_key TEXT NOT NULL, name TEXT NOT NULL, value TEXT NOT NULL,
					encrypted_value BLOB NOT NULL, path TEXT NOT NULL,
					expires_utc INTEGER NOT NULL, has_expires INTEGER NOT NULL,
					is_secure INTEGER NOT NULL, is_httponly INTEGER NOT NULL,
					samesite INTEGER NOT NULL, top_frame_site_key TEXT NOT NULL
				 );",
			)
			.expect("the schema");
		connection
			.execute("INSERT INTO meta (key, value) VALUES ('version', ?1)", [version.to_string()])
			.expect("the version");
		connection
	}

	/// Inserts a cookie row.
	fn insert(
		connection: &Connection,
		host: &str,
		name: &str,
		value: &str,
		encrypted: &[u8],
		expires_utc: i64,
		has_expires: i64,
		secure: i64,
		http_only: i64,
		same_site: i64,
		partition: &str,
	) {
		connection
			.execute(
				"INSERT INTO cookies VALUES (?1, ?2, ?3, ?4, '/app', ?5, ?6, ?7, ?8, ?9, ?10)",
				rusqlite::params![
					host,
					name,
					value,
					encrypted,
					expires_utc,
					has_expires,
					secure,
					http_only,
					same_site,
					partition
				],
			)
			.expect("the cookie");
	}

	/// A future Unix time in Chrome's microseconds-since-1601 column.
	fn chrome_at(unix: f64) -> i64 {
		((unix + CHROME_EPOCH) * 1_000_000.0) as i64
	}

	#[test]
	fn pbkdf2_hmac_sha1_matches_rfc_6070() {
		let mut out = [0u8; 20];
		pbkdf2_sha1(b"password", b"salt", 1, &mut out);
		assert_eq!(out, [
			0x0c, 0x60, 0xc8, 0x0f, 0x96, 0x1f, 0x0e, 0x71, 0xf3, 0xa9, 0xb5, 0x24, 0xaf, 0x60, 0x12,
			0x06, 0x2f, 0xe0, 0x37, 0xa6,
		]);
		let mut out = [0u8; 20];
		pbkdf2_sha1(b"password", b"salt", 2, &mut out);
		assert_eq!(out, [
			0xea, 0x6c, 0x01, 0x4d, 0xc7, 0x2d, 0x6f, 0x8c, 0xcd, 0x1e, 0xd9, 0x2a, 0xce, 0x1d, 0x41,
			0xf0, 0xd8, 0xde, 0x89, 0x57,
		]);
	}

	#[test]
	fn decrypts_v10_and_v11_cookies_with_the_host_prefix() {
		let key = derive_key(b"secret", 1);
		let host = "accounts.example.com";
		let mut payload = Sha256::digest(host.as_bytes()).to_vec();
		payload.extend_from_slice(b"session-token");
		for prefix in [b"v10".as_slice(), b"v11".as_slice()] {
			let mut encrypted = prefix.to_vec();
			encrypted.extend(encrypt(&key, &payload));
			assert_eq!(
				decrypt(&encrypted, &key, host, 24).as_deref(),
				Some("session-token"),
				"{prefix:?}"
			);
			assert_eq!(decrypt(&encrypted, &key, "other.example.com", 24), None);
			assert_eq!(decrypt(&encrypted, &derive_key(b"wrong", 1), host, 24), None);
		}
		// Before database version 24 the plaintext carries no host prefix.
		let mut old = b"v10".to_vec();
		old.extend(encrypt(&key, b"old-token"));
		assert_eq!(decrypt(&old, &key, host, 23).as_deref(), Some("old-token"));
	}

	#[test]
	fn reads_plain_encrypted_expired_and_partitioned_cookies() {
		let dir = tempdir().expect("a temp directory");
		let path = dir.path().join("Cookies");
		let connection = database(&path, 24);
		let key = derive_key(b"secret", 1);
		let mut payload = Sha256::digest(b".example.com").to_vec();
		payload.extend_from_slice(b"token");
		let mut encrypted = b"v11".to_vec();
		encrypted.extend(encrypt(&key, &payload));
		let now = 1_800_000_000.0;
		let future = chrome_at(now + 3600.0);
		insert(&connection, ".example.com", "session", "", &encrypted, future, 1, 1, 1, 1, "");
		insert(&connection, "example.com", "plain", "value", &[], 0, 0, 0, 0, 0, "");
		insert(
			&connection,
			"example.com",
			"old",
			"gone",
			&[],
			chrome_at(now - 3600.0),
			1,
			0,
			0,
			-1,
			"",
		);
		insert(
			&connection,
			"example.com",
			"third",
			"party",
			&[],
			future,
			1,
			0,
			0,
			0,
			"https://top.example",
		);
		drop(connection);

		let read = read_database(&path, &[b"secret".to_vec()], 1, now).expect("reads");
		assert_eq!((read.cookies.len(), read.skipped, read.attempted, read.decrypted), (2, 2, 1, 1));
		let session = &read.cookies[0];
		assert_eq!(session, &WebCookie {
			name:      String::from("session"),
			value:     String::from("token"),
			domain:    String::from(".example.com"),
			path:      String::from("/app"),
			expires:   Some(chrome_time(future)),
			http_only: true,
			secure:    true,
			same_site: Some(String::from("Lax")),
		});
		let plain = &read.cookies[1];
		assert_eq!(
			(plain.name.as_str(), plain.value.as_str(), plain.expires, plain.same_site.as_deref()),
			("plain", "value", None, Some("None"))
		);
	}

	#[test]
	fn a_database_with_no_key_reports_no_key() {
		let dir = tempdir().expect("a temp directory");
		let path = dir.path().join("Cookies");
		let connection = database(&path, 24);
		let mut payload = Sha256::digest(b"example.com").to_vec();
		payload.extend_from_slice(b"token");
		let key = derive_key(b"secret", 1);
		let mut encrypted = b"v10".to_vec();
		encrypted.extend(encrypt(&key, &payload));
		insert(&connection, "example.com", "session", "", &encrypted, 0, 0, 0, 0, -1, "");
		drop(connection);

		let read = read_database(&path, &[b"wrong".to_vec()], 1, 0.0).expect("reads");
		assert_eq!((read.cookies.len(), read.attempted, read.decrypted), (0, 1, 0));
	}

	fn chrome_root(root: &Path) -> PathBuf {
		if cfg!(target_os = "macos") {
			root.join("Google/Chrome")
		} else {
			root.join("google-chrome")
		}
	}

	fn chromium_root(root: &Path) -> PathBuf {
		if cfg!(target_os = "macos") {
			root.join("Chromium")
		} else {
			root.join("chromium")
		}
	}

	#[test]
	fn finds_the_profile_chrome_used_last() {
		let dir = tempdir().expect("a temp directory");
		let chrome = chrome_root(dir.path());
		fs::create_dir_all(chrome.join("Default")).expect("Default");
		fs::create_dir_all(chrome.join("Profile 1/Network")).expect("Profile 1");
		fs::write(chrome.join("Default/Cookies"), b"").expect("Default cookies");
		fs::write(chrome.join("Profile 1/Network/Cookies"), b"").expect("Profile 1 cookies");
		fs::write(chrome.join("Local State"), r#"{"profile":{"last_used":"Profile 1"}}"#)
			.expect("Local State");
		let located = locate_in(dir.path()).expect("a profile");
		assert_eq!(located.brand, Brand::Chrome);
		assert_eq!(located.profile, "Profile 1");
		assert_eq!(located.cookies, chrome.join("Profile 1/Network/Cookies"));

		// A last-used profile without cookies falls back to one that has them.
		fs::remove_file(chrome.join("Profile 1/Network/Cookies")).expect("remove");
		fs::remove_dir_all(chrome.join("Profile 1")).expect("remove dir");
		let fallback = locate_in(dir.path()).expect("the Default profile");
		assert_eq!(fallback.profile, "Default");
		assert_eq!(fallback.cookies, chrome.join("Default/Cookies"));
	}

	#[test]
	fn compares_chrome_and_chromium_by_their_cookie_database() {
		let dir = tempdir().expect("a temp directory");
		let chrome_install = chrome_root(dir.path());
		let chromium_install = chromium_root(dir.path());
		let chrome = chrome_install.join("Default");
		let chromium = chromium_install.join("Default");
		fs::create_dir_all(&chrome).expect("Chrome");
		fs::create_dir_all(&chromium).expect("Chromium");
		let set_modified = |path: &Path, seconds: u64| {
			let file = fs::File::options()
				.write(true)
				.open(path)
				.expect("cookie database");
			file
				.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(seconds))
				.expect("modified time");
		};
		let chrome_cookies = chrome.join("Cookies");
		let chromium_cookies = chromium.join("Cookies");
		fs::write(&chrome_cookies, b"").expect("Chrome cookies");
		fs::write(&chromium_cookies, b"").expect("Chromium cookies");
		set_modified(&chrome_cookies, 10);
		set_modified(&chromium_cookies, 20);
		assert_eq!(locate_in(dir.path()).expect("a browser").brand, Brand::Chromium);
		set_modified(&chrome_cookies, 30);
		assert_eq!(locate_in(dir.path()).expect("a browser").brand, Brand::Chrome);
		fs::remove_dir_all(&chrome_install).expect("remove Chrome");
		assert_eq!(locate_in(dir.path()).expect("a browser").brand, Brand::Chromium);
	}
}
