//! The system spell checker (Chromium's spellcheck through the platform
//! service, as Electron uses it): misspellings, replacement guesses,
//! autocorrection, word completion and the user dictionary.
//!
//! macOS uses `NSSpellChecker` (on one dedicated thread, which the shared
//! checker needs for a stable thread identity; the main thread creates it,
//! so it must run its dispatch queue), Windows `ISpellChecker`
//! (Windows 8+), iOS `UITextChecker` (on the main thread, without
//! autocorrection). The web has no spelling service a canvas can reach, and
//! the Linux host drives none: [`available`] is `false` there and every
//! call returns nothing.
//!
//! Every function is thread-safe and blocking (it waits for the service):
//! check text from a worker thread; the UI thread may ask for one word's
//! guesses or learn or ignore one (a context menu does). Ranges are UTF-8
//! byte ranges into the text passed, on character boundaries.
#![cfg_attr(
	linux_desktop,
	expect(
		clippy::missing_const_for_fn,
		reason = "the Linux backend is const stubs; the API stays non-const for the real backends"
	)
)]

use std::ops::Range;

#[cfg(target_os = "android")]
use crate::android::spelling as imp;
#[cfg(target_os = "ios")]
use crate::ios::spelling as imp;
#[cfg(linux_desktop)]
use crate::linux::spelling as imp;
#[cfg(target_os = "macos")]
use crate::mac::spelling as imp;
#[cfg(wasm)]
use crate::web::spelling as imp;
#[cfg(target_env = "ohos")]
#[path = "web/spelling.rs"]
mod imp;
#[cfg(windows)]
use crate::win::spelling as imp;

/// Whether the platform has a spelling service.
pub fn available() -> bool {
	imp::available()
}

/// The languages the service can check (BCP 47 tags such as `en-US`).
pub fn languages() -> Vec<String> {
	imp::languages()
}

/// The misspelled words of `text` in `language` (`None`: detect the
/// language, or the user's preferred one).
pub fn check(text: &str, language: Option<&str>) -> Vec<Range<usize>> {
	imp::check(text, language)
}

/// Replacement suggestions for the misspelled word at `word` in `text`,
/// best first.
pub fn guesses(text: &str, word: Range<usize>, language: Option<&str>) -> Vec<String> {
	imp::guesses(text, word, language)
}

/// The correction the system would apply automatically to the word at
/// `word` (its autocorrect), if it is confident.
pub fn correction(text: &str, word: Range<usize>, language: Option<&str>) -> Option<String> {
	imp::correction(text, word, language)
}

/// Completions of the partial word at `word`, best first (empty off
/// macOS).
pub fn completions(text: &str, word: Range<usize>, language: Option<&str>) -> Vec<String> {
	imp::completions(text, word, language)
}

/// Adds `word` to the user's dictionary (every app sees it).
pub fn learn(word: &str) {
	imp::learn(word);
}

/// Removes `word` from the user's dictionary.
pub fn unlearn(word: &str) {
	imp::unlearn(word);
}

/// Stops reporting `word` as misspelled in this process (until exit).
pub fn ignore(word: &str) {
	imp::ignore(word);
}
