//! Image URLs GitHub signs for a rendered comment or description. Keep them
//! separate from Markdown: they expire and are only for the image fetch.

use std::{collections::BTreeMap, fmt, sync::Arc};

use serde::{Deserialize, Deserializer};
use stencil_markdown::markup::image_sources;

const UPLOAD: &str = "https://github.com/user-attachments/assets/";
const SIGNED: &str = "https://private-user-images.githubusercontent.com/";

/// The signed fetch URLs for one GitHub body, keyed by upload ID.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub(crate) struct Attachments(Option<Arc<BTreeMap<String, String>>>);

impl Attachments {
	/// A body without signed fetch URLs.
	pub const EMPTY: Self = Self(None);

	/// Whether `body` may need its rendered HTML fetched from GitHub.
	pub fn mentioned_in(body: &str) -> bool {
		body.contains(UPLOAD)
	}

	/// The ID in an attachment URL as written in Markdown.
	pub fn upload_id(src: &str) -> Option<&str> {
		let path = src.strip_prefix(UPLOAD)?;
		let id = path.strip_suffix('/').unwrap_or(path);
		valid_id(id).then_some(id)
	}

	/// IDs for which GitHub supplied a signed URL.
	pub fn uploads(&self) -> impl Iterator<Item = &str> {
		self
			.0
			.iter()
			.flat_map(|urls| urls.keys().map(String::as_str))
	}

	/// The signed fetch URL for attachment `id`.
	pub fn url(&self, id: &str) -> Option<&str> {
		self.0.as_ref()?.get(id).map(String::as_str)
	}

	/// The signed URL GitHub supplied for Markdown `src`.
	#[cfg(test)]
	pub fn signed(&self, src: &str) -> Option<&str> {
		self.url(Self::upload_id(src)?)
	}
}

impl fmt::Debug for Attachments {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Attachments")
			.field("count", &self.0.as_ref().map_or(0, |urls| urls.len()))
			.finish()
	}
}

impl<'de> Deserialize<'de> for Attachments {
	fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
		let Some(html) = Option::<String>::deserialize(d)? else {
			return Ok(Self::EMPTY);
		};
		let mut urls = BTreeMap::new();
		image_sources(&html, |src| {
			if let Some(id) = signed_id(&src) {
				urls.insert(id.to_owned(), src.into_owned());
			}
		});
		Ok(Self((!urls.is_empty()).then(|| Arc::new(urls))))
	}
}

/// GitHub's signed image paths are `/<user>/<upload>-<uuid>.<extension>`.
fn signed_id(src: &str) -> Option<&str> {
	let (path, query) = src.strip_prefix(SIGNED)?.split_once('?')?;
	let (user, file) = path.split_once('/')?;
	let (stem, ext) = file.rsplit_once('.')?;
	let (upload, id) = stem.split_once('-')?;
	let decimal = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
	(decimal(user)
		&& decimal(upload)
		&& valid_id(id)
		&& !ext.is_empty()
		&& ext.bytes().all(|b| b.is_ascii_alphanumeric())
		&& query
			.split('&')
			.any(|p| p.strip_prefix("jwt=").is_some_and(|s| !s.is_empty())))
	.then_some(id)
}

fn valid_id(id: &str) -> bool {
	id.len() == 36
		&& id.bytes().enumerate().all(|(i, b)| match i {
			8 | 13 | 18 | 23 => b == b'-',
			_ => b.is_ascii_hexdigit(),
		})
}
