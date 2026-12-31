use std::{
	borrow::Cow,
	collections::hash_map::Entry,
	sync::{LazyLock, OnceLock},
};

use stencil_hash::{HashMap, HashSet};

use crate::{
	Locale,
	format::{Arg, format_message_cow, pseudo_localize, validate_message},
	state,
};

/// Ends every field of a compiled column.
const END: char = '\0';
/// Stands for a key a language does not translate.
const MISSING: &str = "\u{1}";

static KNOWN_TAGS: LazyLock<HashSet<&'static str>> =
	LazyLock::new(|| crate::known_locales().iter().map(|meta| meta.tag).collect());

/// A catalog of compiled translations, optionally overlaid at runtime.
///
/// [`catalog!`](crate::catalog!) builds one from transposed locale files at
/// compile time (`stencil_i18n_macros::compile`): `keys` holds every message
/// key, sorted, and each language's column one value per key in that order.
/// Every field ends in U+0000; U+0001 stands for a key the language does not
/// translate. A column is split on the first lookup that visits its language.
pub struct Catalog {
	domain:    &'static str,
	keys:      &'static str,
	languages: &'static [(&'static str, &'static str)],
	index:     OnceLock<Index>,
}

struct Index {
	keys:         &'static str,
	ids:          OnceLock<HashMap<&'static str, usize>>,
	languages:    HashMap<Locale, Language>,
	invalid_tags: Vec<&'static str>,
}

/// The columns of one locale: tags that name it alike (`fr_CA`, `fr-CA`) merge,
/// later ones winning.
struct Language {
	first:      &'static str,
	additional: Vec<&'static str>,
	values:     OnceLock<Box<[Option<&'static str>]>>,
}

impl Catalog {
	/// Creates a catalog from compiled columns: `keys` and, per language tag,
	/// its values, encoded as [`Catalog`] describes.
	pub const fn new(
		domain: &'static str,
		keys: &'static str,
		languages: &'static [(&'static str, &'static str)],
	) -> Self {
		Self { domain, keys, languages, index: OnceLock::new() }
	}

	/// Returns the domain used to register and overlay this catalog.
	pub const fn domain(&self) -> &'static str {
		self.domain
	}

	/// Looks up a pattern for the active locale, without formatting arguments.
	pub fn get(&'static self, key: &str) -> Cow<'static, str> {
		let index = self.index();
		let (pattern, pseudo) = state::with_active(|locale, state| {
			let pattern = state
				.overlay(self.domain, locale, key)
				.map(|s| Cow::Owned(s.to_owned()))
				.or_else(|| index.lookup(locale, key).map(Cow::Borrowed));
			(pattern, locale.is_pseudo().then(|| locale.is_rtl()))
		});
		finish_lookup(pattern, pseudo, key)
	}

	/// Looks up a pattern for an explicit locale, without formatting arguments.
	pub fn get_for(&'static self, locale: &Locale, key: &str) -> Cow<'static, str> {
		self
			.pattern_for(locale, key)
			.unwrap_or_else(|| Cow::Owned(key.to_owned()))
	}

	fn pattern_for(&'static self, locale: &Locale, key: &str) -> Option<Cow<'static, str>> {
		let index = self.index();
		let pattern = state::with_active(|_, state| {
			state
				.overlay(self.domain, locale, key)
				.map(|s| Cow::Owned(s.to_owned()))
		})
		.or_else(|| index.lookup(locale, key).map(Cow::Borrowed))?;
		Some(if locale.is_pseudo() {
			Cow::Owned(pseudo_localize(&pattern, locale.is_rtl()))
		} else {
			pattern
		})
	}

	/// Formats a message for the active locale.
	pub fn format(&'static self, key: &str, args: &[(&str, Arg<'_>)]) -> String {
		self.format_for(&state::active_locale(), key, args)
	}

	/// Formats a message for an explicit locale.
	pub fn format_for(
		&'static self,
		locale: &Locale,
		key: &str,
		args: &[(&str, Arg<'_>)],
	) -> String {
		let Some(pattern) = self.pattern_for(locale, key) else {
			return key.to_owned();
		};
		match format_message_cow(locale, &pattern, args) {
			Cow::Owned(formatted) => formatted,
			Cow::Borrowed(_) => pattern.into_owned(),
		}
	}

	/// Returns whether the active locale or a fallback contains the key.
	pub fn has(&'static self, key: &str) -> bool {
		let index = self.index();
		state::with_active(|locale, state| {
			state.overlay(self.domain, locale, key).is_some() || index.lookup(locale, key).is_some()
		})
	}

	/// Lists the locales with compiled translations, in canonical tag order.
	pub fn locales(&'static self) -> Vec<Locale> {
		let mut locales: Vec<_> = self.index().languages.keys().cloned().collect();
		locales.sort_unstable();
		locales
	}

	/// Lists the compiled translation keys, in lexicographic order.
	pub fn keys(&self) -> Vec<&'static str> {
		self.keys.split_terminator(END).collect()
	}

	/// Validates column lengths, message syntax and argument schemas. Partial
	/// translations use a missing field for each untranslated key; shared keys
	/// must agree with English. File syntax is checked when the catalog
	/// compiles.
	pub fn validate(&'static self) -> Result<(), Vec<String>> {
		let index = self.index();
		let keys = self.keys();
		let mut errors: Vec<_> = index
			.invalid_tags
			.iter()
			.map(|tag| format!("{}/{tag}: invalid locale tag", self.domain))
			.collect();
		// Check the original columns: merging aliases can mask a short one.
		for &(tag, text) in self.languages {
			let count = column(text).count();
			if count != keys.len() {
				errors.push(format!("{}/{tag}: {count} values for {} keys", self.domain, keys.len()));
			}
		}
		let english: Vec<_> = index.languages.get("en").map_or_default(|language| {
			language
				.values()
				.iter()
				.zip(&keys)
				.map(|(message, key)| match validate_message((*message)?) {
					Ok(schema) => Some(schema),
					Err(error) => {
						errors.push(format!("{}/en:{key}: {error}", self.domain));
						None
					},
				})
				.collect()
		});
		for (locale, language) in &index.languages {
			if locale == &Locale::EN {
				continue;
			}
			for (id, (message, key)) in language.values().iter().zip(&keys).enumerate() {
				let Some(message) = message else {
					continue;
				};
				match validate_message(message) {
					Ok(schema) => {
						if let Some(Some(expected)) = english.get(id)
							&& expected != &schema
						{
							errors.push(format!(
								"{}/{locale}:{key}: arguments {:?} do not match English {:?}",
								self.domain, schema.vars, expected.vars
							));
						}
					},
					Err(error) => errors.push(format!("{}/{locale}:{key}: {error}", self.domain)),
				}
			}
		}
		if errors.is_empty() {
			Ok(())
		} else {
			errors.sort_unstable();
			Err(errors)
		}
	}

	pub(crate) fn compiled(&'static self, locale: &Locale, key: &str) -> Option<&'static str> {
		self.index().lookup(locale, key)
	}

	fn index(&'static self) -> &'static Index {
		// Initialize before taking a state read lock: registration takes its
		// write lock. Splitting columns below never accesses global state.
		self.index.get_or_init(|| {
			let mut index = Index {
				keys:         self.keys,
				ids:          OnceLock::new(),
				languages:    HashMap::default(),
				invalid_tags: Vec::new(),
			};
			index.languages.reserve(self.languages.len());
			for &(tag, column) in self.languages {
				let locale = if KNOWN_TAGS.contains(tag) {
					Locale::borrowed(tag)
				} else if let Ok(locale) = Locale::parse(tag) {
					locale
				} else {
					index.invalid_tags.push(tag);
					continue;
				};
				match index.languages.entry(locale) {
					Entry::Vacant(entry) => {
						entry.insert(Language {
							first:      column,
							additional: Vec::new(),
							values:     OnceLock::new(),
						});
					},
					Entry::Occupied(mut entry) => entry.get_mut().additional.push(column),
				}
			}
			state::register_catalog(self);
			index
		})
	}
}

impl Index {
	fn lookup(&self, locale: &Locale, key: &str) -> Option<&'static str> {
		let id = *self
			.ids
			.get_or_init(|| self.keys.split_terminator(END).zip(0..).collect())
			.get(key)?;
		locale
			.fallback_tags()
			.find_map(|tag| self.languages.get(tag)?.values().get(id).copied().flatten())
	}
}

impl Language {
	fn values(&self) -> &[Option<&'static str>] {
		self.values.get_or_init(|| {
			let mut values: Vec<_> = column(self.first).collect();
			for &other in &self.additional {
				let mut other = column(other);
				for (value, replacement) in values.iter_mut().zip(&mut other) {
					*value = replacement.or(*value);
				}
				values.extend(other);
			}
			values.into_boxed_slice()
		})
	}
}

fn column(text: &'static str) -> impl Iterator<Item = Option<&'static str>> {
	text
		.split_terminator(END)
		.map(|value| (value != MISSING).then_some(value))
}

fn finish_lookup(
	pattern: Option<Cow<'static, str>>,
	pseudo: Option<bool>,
	key: &str,
) -> Cow<'static, str> {
	match (pattern, pseudo) {
		(Some(text), Some(rtl)) => Cow::Owned(pseudo_localize(&text, rtl)),
		(Some(text), None) => text,
		(None, _) => Cow::Owned(key.to_owned()),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn borrows_compiled_messages_through_locale_fallbacks() {
		static CATALOG: Catalog =
			Catalog::new("catalog-borrow-test", "hello\0section.other\0title\0", &[
				("en", "Hello {name}\0strict\0Title\0"),
				("fr", "Bonjour {name}\0\u{1}\0\u{1}\0"),
				("zh-Hant", "\u{1}\0\u{1}\0標題\0"),
			]);
		let fr = Locale::parse("fr-CA").unwrap();
		let zh = Locale::parse("zh-HK").unwrap();
		assert!(matches!(CATALOG.get_for(&fr, "title"), Cow::Borrowed("Title")));
		assert!(matches!(CATALOG.get_for(&zh, "title"), Cow::Borrowed("標題")));
		assert_eq!(CATALOG.format_for(&fr, "hello", &[("name", "Ada".into())]), "Bonjour Ada");
		assert_eq!(CATALOG.get_for(&Locale::EN, "section.other"), "strict");
		assert_eq!(CATALOG.get_for(&Locale::EN, "unknown"), "unknown");
		assert_eq!(
			CATALOG.format_for(&Locale::EN, "unknown {name}", &[("name", "Ada".into())]),
			"unknown {name}"
		);
		assert_eq!(CATALOG.keys(), ["hello", "section.other", "title"]);
		assert!(
			state::registered_catalogs()
				.iter()
				.any(|&catalog| std::ptr::eq(catalog, &CATALOG))
		);
		assert!(CATALOG.validate().is_ok());
		let pseudo = CATALOG.format_for(&Locale::EN_XA, "hello", &[("name", "Ada".into())]);
		assert!(pseudo.starts_with("[Ħëľľô Ada"));
	}

	#[test]
	fn lists_locales_without_splitting_and_only_splits_visited_fallbacks() {
		static CATALOG: Catalog = Catalog::new("catalog-lazy-test", "bye\0hello\0title\0", &[
			("en", "\u{1}\0\u{1}\0Title\0"),
			("fr_CA", "Au revoir\0Allô\0\u{1}\0"),
			("fr", "\u{1}\0\u{1}\0Titre\0"),
			("FR-ca", "\u{1}\0Salut\0\u{1}\0"),
			("zh-Hant", "\u{1}\0\u{1}\0標題\0"),
		]);
		let fr = Locale::parse("fr").unwrap();
		let fr_ca = Locale::parse("fr-CA").unwrap();
		let zh = Locale::parse("zh-Hant").unwrap();
		assert_eq!(CATALOG.locales(), [Locale::EN, fr, fr_ca.clone(), zh]);
		let languages = &CATALOG.index().languages;
		assert!(
			languages
				.values()
				.all(|language| language.values.get().is_none())
		);

		assert_eq!(
			state::lookup_domain(CATALOG.domain(), &fr_ca, "hello", &[]).as_deref(),
			Some("Salut")
		);
		assert!(languages["fr-CA"].values.get().is_some());
		assert!(languages["fr"].values.get().is_none());
		assert!(languages["en"].values.get().is_none());

		state::with_locale(fr_ca, || {
			assert!(matches!(CATALOG.get("bye"), Cow::Borrowed("Au revoir")));
			assert!(matches!(CATALOG.get("title"), Cow::Borrowed("Titre")));
			assert!(CATALOG.has("title"));
		});
		assert!(languages["fr"].values.get().is_some());
		assert!(languages["en"].values.get().is_none());

		assert_eq!(CATALOG.keys(), ["bye", "hello", "title"]);
		assert!(languages["zh-Hant"].values.get().is_none());
	}

	#[test]
	fn registered_domain_lookup_can_initialize_a_cold_catalog() {
		static CATALOG: Catalog =
			Catalog::new("catalog-cold-domain-test", "title\0", &[("en", "Title\0")]);
		assert!(CATALOG.index.get().is_none());
		state::register_catalog(&CATALOG);
		assert_eq!(
			state::lookup_domain(CATALOG.domain(), &Locale::EN, "title", &[]).as_deref(),
			Some("Title")
		);
	}

	#[test]
	fn mismatched_columns_report_errors_and_fall_back_per_key() {
		static CATALOG: Catalog = Catalog::new("catalog-length-test", "a\0b\0c\0", &[
			("en", "One\0Two\0"),
			("fr", "Un\0"),
			("de", "Eins\0Zwei\0Drei\0Vier\0"),
		]);
		let fr = Locale::parse("fr").unwrap();
		assert_eq!(CATALOG.get_for(&fr, "a"), "Un");
		assert_eq!(CATALOG.get_for(&fr, "b"), "Two");
		assert_eq!(CATALOG.get_for(&fr, "c"), "c");
		assert_eq!(CATALOG.get_for(&Locale::EN, "c"), "c");
		let errors = CATALOG.validate().unwrap_err();
		assert_eq!(errors.len(), 3);
		for tag in ["en", "fr", "de"] {
			assert!(
				errors
					.iter()
					.any(|error| error.contains(&format!("/{tag}:")))
			);
		}
	}

	#[test]
	fn alias_columns_keep_extra_translations_without_masking_length_errors() {
		static CATALOG: Catalog = Catalog::new("catalog-alias-test", "a\0b\0", &[
			("fr_CA", "Un\0"),
			("fr-CA", "\u{1}\0Deux\0"),
		]);
		let locale = Locale::parse("fr-CA").unwrap();
		assert_eq!(CATALOG.get_for(&locale, "a"), "Un");
		assert_eq!(CATALOG.get_for(&locale, "b"), "Deux");
		let errors = CATALOG.validate().unwrap_err();
		assert_eq!(errors.len(), 1);
		assert!(errors[0].contains("fr_CA"));
	}

	#[test]
	fn reports_invalid_tags_syntax_and_placeholder_errors_together() {
		static CATALOG: Catalog = Catalog::new("catalog-errors-test", "bad\0hello\0ignored\0", &[
			("en", "\u{1}\0Hello {name}\0\u{1}\0"),
			("fr", "Bonjour {\0Bonjour {person}\0\u{1}\0"),
			("invalid tag", "\u{1}\0\u{1}\0Ignored\0"),
		]);
		assert_eq!(CATALOG.get_for(&Locale::EN, "hello"), "Hello {name}");
		assert!(CATALOG.index().languages["fr"].values.get().is_none());
		let errors = CATALOG.validate().unwrap_err();
		assert_eq!(errors.len(), 3);
		assert!(
			errors
				.iter()
				.any(|error| error.contains("invalid tag: invalid locale tag"))
		);
		assert!(errors.iter().any(|error| error.contains("fr:bad")));
		assert!(
			errors
				.iter()
				.any(|error| error.contains("do not match English"))
		);
	}
}
