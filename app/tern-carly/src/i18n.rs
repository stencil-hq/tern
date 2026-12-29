//! The engine's messages, under the name the assistant is shown by
//! ([`crate::name`]).

use std::borrow::Cow;

use stencil_i18n::Arg;

#[allow(dead_code, reason = "catalog macro defines every lookup helper")]
mod messages {
	stencil_i18n::catalog! {
		domain: "stencil-carly",
		files: ["locales/messages.toml"],
	}
}

pub use messages::CATALOG;

/// Looks up a message for the active locale.
pub fn t(key: &str) -> Cow<'static, str> {
	crate::name::t(&CATALOG, key)
}

/// Formats a message with named arguments for the active locale.
pub fn tf(key: &str, args: &[(&str, Arg<'_>)]) -> String {
	crate::name::tf(&CATALOG, key, args)
}

#[cfg(test)]
mod tests {
	use stencil_i18n::{Locale, with_locale};

	#[test]
	fn validates() {
		assert!(super::CATALOG.validate().is_ok());
	}

	#[test]
	fn pseudo_localizes() {
		with_locale(Locale::EN_XA, || {
			let text = stencil_i18n::tr!("status.stopped");
			assert!(text.starts_with('['), "{text}");
			assert_ne!(text, "Stopped");
		});
	}
}
