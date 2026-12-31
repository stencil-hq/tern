//! Directory URLs for the standalone pinned font catalog.

use std::sync::Arc;

use url::Url;

const DEFAULT: &str = "https://raw.githubusercontent.com/";

/// Normalized catalog base URL so canvases using the same source share loads.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub(super) struct FontBase(Option<Arc<str>>);

impl FontBase {
	/// Resolves an HTTP(S) mirror directory against the document's base URL.
	pub(super) fn parse(value: &str, page_base: Option<&str>) -> Option<Self> {
		if value.trim_ascii().is_empty() {
			return None;
		}
		let page_base = page_base.and_then(|base| Url::parse(base).ok());
		let url = Url::options()
			.base_url(page_base.as_ref())
			.parse(value)
			.ok()?;
		if !matches!(url.scheme(), "http" | "https")
			|| !url.username().is_empty()
			|| url.password().is_some()
			|| url.query().is_some()
			|| url.fragment().is_some()
		{
			return None;
		}
		let mut href = String::from(url);
		if !href.ends_with('/') {
			href.push('/');
		}
		Some(Self((href != DEFAULT).then(|| href.into())))
	}

	/// Appends a pinned catalog path without re-encoding the filename.
	pub(super) fn asset_url(&self, path: &str) -> String {
		let base = self.0.as_deref().unwrap_or(DEFAULT);
		format!("{base}{path}")
	}
}

#[cfg(test)]
mod tests {
	use super::FontBase;

	#[test]
	fn standalone_font_urls_preserve_the_catalog_path() {
		let page = Some("https://app.example/embed/index.html");
		let path = "google/fonts/1179807583d55291a13604e30b6affd988d08bb4/ofl/notosansthai/\
		            NotoSansThai%5Bwdth,wght%5D.ttf";
		assert_eq!(
			FontBase::default().asset_url(path),
			format!("https://raw.githubusercontent.com/{path}")
		);
		for (base, expected) in [
			("/fonts/", "https://app.example/fonts/"),
			("/fonts", "https://app.example/fonts/"),
			("fonts/", "https://app.example/embed/fonts/"),
			("https://cdn.example", "https://cdn.example/"),
			("https://cdn.example/fonts", "https://cdn.example/fonts/"),
		] {
			let base = FontBase::parse(base, page).unwrap();
			assert_eq!(base.asset_url(path), format!("{expected}{path}"));
		}
	}

	#[test]
	fn rejects_base_urls_that_cannot_prefix_a_static_path() {
		for base in [
			"",
			"https://[invalid]",
			"data:text/plain,fonts",
			"https://user:pass@cdn.example/fonts",
			"/fonts?token=secret",
			"/fonts?",
			"/fonts#",
		] {
			assert!(FontBase::parse(base, Some("https://app.example/embed/")).is_none(), "{base}");
		}
	}
}
