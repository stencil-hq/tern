//! The name this process shows the assistant under.
//!
//! Messages and labels are written with "Carly" in them, in Latin letters in
//! every language. A window that renamed her ([`show`]) gets them with the
//! user's name instead: [`named`] for text that holds nothing else, [`t`] and
//! [`tf`] for a catalog's messages, whose arguments stay as they were given.
//! A daemon hosting Carlys shows none, so what it words says Carly.

use std::borrow::Cow;

use parking_lot::RwLock;
use stencil_i18n::{Arg, Catalog};

use crate::NAME;

/// The name shown; `None`: the default.
static SHOWN: RwLock<Option<Box<str>>> = RwLock::new(None);

/// The argument a pattern takes the name through.
const SLOT: &str = "carly.name";

/// Calls the assistant `name` in everything shown from now on; returns
/// whether that changed anything.
pub fn show(name: &str) -> bool {
	let name = (name != NAME).then_some(name);
	if SHOWN.read().as_deref() == name {
		return false;
	}
	*SHOWN.write() = name.map(Box::from);
	true
}

/// `text` with the shown name in place of "Carly". For text written with
/// her name and nothing of the user's: every "Carly" in it is replaced.
pub fn named(text: Cow<'static, str>) -> Cow<'static, str> {
	match SHOWN.read().as_deref() {
		Some(name) if text.contains(NAME) => Cow::Owned(text.replace(NAME, name)),
		_ => text,
	}
}

/// `catalog`'s message `key` for the active locale, under the shown name.
pub fn t(catalog: &'static Catalog, key: &str) -> Cow<'static, str> {
	named(catalog.get(key))
}

/// `catalog`'s message `key` formatted with `args` for the active locale,
/// under the shown name. Only the message is renamed: a file, a branch or an
/// error passed in `args` keeps its "Carly".
pub fn tf(catalog: &'static Catalog, key: &str, args: &[(&str, Arg<'_>)]) -> String {
	let shown = SHOWN.read();
	let Some(name) = shown.as_deref() else {
		return catalog.format(key, args);
	};
	let pattern = catalog.get(key);
	if !pattern.contains(NAME) {
		return catalog.format(key, args);
	}
	// The name goes in as an argument, so braces in it are not parsed.
	let pattern = pattern.replace(NAME, &format!("{{{SLOT}}}"));
	let mut all = Vec::with_capacity(args.len() + 1);
	all.extend_from_slice(args);
	all.push((SLOT, Arg::Str(name)));
	stencil_i18n::format_message(&stencil_i18n::active_locale(), &pattern, &all)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::i18n::CATALOG;

	/// Runs `check` with the assistant shown as `name`.
	fn shown_as(name: &str, check: impl FnOnce()) {
		show(name);
		check();
		show(NAME);
	}

	#[test]
	fn a_message_is_renamed_and_its_arguments_are_not() {
		let failed = |error: &str| tf(&CATALOG, "error.prepare", &[("error", Arg::Str(error))]);
		assert_eq!(failed("no Carly.md"), "cannot prepare Carly's state: no Carly.md");
		shown_as("Ada", || {
			assert_eq!(failed("no Carly.md"), "cannot prepare Ada's state: no Carly.md");
			assert_eq!(t(&CATALOG, "error.busy"), "Ada is busy");
			assert_eq!(t(&CATALOG, "status.stopped"), "Stopped");
		});
		assert_eq!(t(&CATALOG, "error.busy"), "Carly is busy");
	}

	#[test]
	fn a_name_with_braces_or_the_default_in_it_is_shown_as_typed() {
		let failed = |error: &str| tf(&CATALOG, "error.prepare", &[("error", Arg::Str(error))]);
		shown_as("{error}", || assert_eq!(failed("full"), "cannot prepare {error}'s state: full"));
		shown_as("Carly Two", || {
			assert_eq!(failed("full"), "cannot prepare Carly Two's state: full");
			assert_eq!(named("Ask Carly…".into()), "Ask Carly Two…");
		});
	}
}
