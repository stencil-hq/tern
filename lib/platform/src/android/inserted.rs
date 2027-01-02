//! Pictures the keyboard inserts, from the moment one is picked until its
//! paste has read it: how long a paste waits for one, and how many may wait.

use std::{
	sync::{Arc, OnceLock},
	time::{Duration, Instant},
};

use stencil_filetype::clipboard::sniff_picture;

use crate::{ClipboardData, Image};

/// The largest picture of a keyboard's decoded.
const LIMITS: stencil_image::Limits =
	stencil_image::Limits { side: 16_384, pixels: 64 * 1024 * 1024 };

/// How long a paste waits for a picture, from when it was picked; the paste
/// is dropped after that. What is typed meanwhile waits behind it, and the
/// activity gives up reading then too (`StencilActivity.PICTURE_READ_MS`).
pub(super) const INSERT_WAIT: Duration = Duration::from_millis(1_800);

/// The most pictures held at once, read or not.
const MAX_PLACES: usize = 4;

/// Counts the pictures held: each keeps its place until its paste has read
/// it or it is dropped, so the bytes waiting for a slow paste stay bounded.
#[derive(Default)]
pub(super) struct Places(Arc<()>);

impl Places {
	/// Whether another picture may be taken.
	pub fn room(&self) -> bool {
		Arc::strong_count(&self.0) <= MAX_PLACES
	}

	/// The picture just picked, whose bytes `answer` gets before `deadline`.
	pub fn take(&self, answer: flume::Receiver<Vec<u8>>, deadline: Instant) -> Inserted {
		Inserted(Arc::new(Inserting {
			answer,
			deadline,
			picture: OnceLock::new(),
			_place: Arc::clone(&self.0),
		}))
	}
}

/// A picture the keyboard inserts, as the clipboard its paste reads: the
/// activity may still be reading it, so reads wait for it, off the UI
/// thread ([`Clipboard::detach`](crate::Clipboard::detach)).
#[derive(Clone)]
pub(super) struct Inserted(Arc<Inserting>);

struct Inserting {
	/// Gets the picture's bytes; closed when it could not be read.
	answer:   flume::Receiver<Vec<u8>>,
	/// When reads stop waiting.
	deadline: Instant,
	/// What came, with its MIME type, once a read waited for it.
	picture:  OnceLock<Option<(String, Vec<u8>)>>,
	/// Its place among [`Places`].
	_place:   Arc<()>,
}

impl Inserted {
	/// The picture's MIME type and bytes, waiting for them at most until
	/// the deadline.
	fn picture(&self) -> Option<&(String, Vec<u8>)> {
		let Inserting { answer, deadline, picture, .. } = &*self.0;
		picture
			.get_or_init(|| {
				let bytes = answer
					.recv_deadline(*deadline)
					.inspect_err(|error| tracing::info!(%error, "no picture came from the keyboard"))
					.ok()?;
				let kind = sniff_picture(&bytes)?;
				Some((kind.mime().to_owned(), bytes))
			})
			.as_ref()
	}
}

impl crate::Clipboard for Inserted {
	fn text(&self) -> Option<String> {
		None
	}

	fn data(&self) -> ClipboardData {
		ClipboardData {
			image: self.picture().and_then(|(_, bytes)| decode(bytes, LIMITS)),
			..ClipboardData::default()
		}
	}

	fn data_undecoded(&self) -> ClipboardData {
		ClipboardData::default()
	}

	fn types(&self) -> Vec<String> {
		self
			.picture()
			.map(|(mime, _)| mime.clone())
			.into_iter()
			.collect()
	}

	fn flavors(&self, types: &[&str]) -> Vec<(String, Vec<u8>)> {
		self
			.picture()
			.filter(|(mime, _)| types.contains(&mime.as_str()))
			.cloned()
			.into_iter()
			.collect()
	}

	fn inserted(&self) -> bool {
		true
	}
}

/// The size and straight-alpha pixels of `bytes`, in a format stencil-image
/// reads and within `limits`, as an image at scale 1.
pub(super) fn decode(bytes: &[u8], limits: stencil_image::Limits) -> Option<Image> {
	let format = stencil_image::Format::sniff(bytes)?;
	let image = stencil_image::decode(format, bytes, limits)
		.inspect_err(|error| tracing::debug!(%error, "cannot decode the picture"))
		.ok()?;
	Some(Image {
		width:    image.width,
		height:   image.height,
		scale:    1.0,
		pixels:   Arc::from(image.pixels),
		template: false,
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Pictures already read from their providers keep their places while
	/// their pastes wait, and give them back once dropped.
	#[test]
	fn answered_pictures_keep_their_places_until_dropped() {
		let places = Places::default();
		let mut held = Vec::new();
		while places.room() {
			assert!(held.len() < MAX_PLACES, "no bound on the pictures held");
			let (answer, bytes) = flume::bounded(1);
			held.push(places.take(bytes, Instant::now() + INSERT_WAIT));
			answer.send(vec![0]).expect("a reader");
		}
		assert_eq!(held.len(), MAX_PLACES);
		held.pop();
		assert!(places.room());
	}
}
