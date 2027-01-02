//! Wire media types shared by file servers, clipboards, attachments and
//! notebook bundles. Keep arbitrary incoming MIME values intact; compare their
//! essence only when choosing a handler.

/// The case-preserving type and subtype without parameters or surrounding
/// whitespace.
pub fn essence(value: &str) -> &str {
	value.split_once(';').map_or(value, |(bare, _)| bare).trim()
}

/// Whether two declarations have the same case-insensitive essence.
pub fn is(value: &str, expected: &str) -> bool {
	essence(value).eq_ignore_ascii_case(essence(expected))
}

/// The case-preserving top-level family of a media type with a nonempty
/// subtype.
pub fn family(value: &str) -> Option<&str> {
	let (family, subtype) = essence(value).split_once('/')?;
	(!family.is_empty() && !subtype.is_empty()).then_some(family)
}

/// The case-preserving subtype of a declaration with a nonempty family and
/// subtype.
pub fn subtype(value: &str) -> Option<&str> {
	let (major, minor) = essence(value).split_once('/')?;
	(!major.is_empty() && !minor.is_empty()).then_some(minor)
}

/// The catalog class, or the broad family of an unregistered media subtype.
pub fn class(value: &str) -> Option<crate::Class> {
	use crate::{Class, FileType};
	if let Some(kind) = FileType::from_mime(value) {
		return Some(kind.class());
	}
	let family = family(value)?;
	if family.eq_ignore_ascii_case("image") {
		Some(Class::Image)
	} else if family.eq_ignore_ascii_case("audio") {
		Some(Class::Audio)
	} else if family.eq_ignore_ascii_case("video") {
		Some(Class::Video)
	} else if family.eq_ignore_ascii_case("text") {
		Some(Class::Text)
	} else {
		None
	}
}

/// Whether the declaration names a member of `expected`, including unregistered
/// subtypes.
pub fn is_family(value: &str, expected: &str) -> bool {
	family(value).is_some_and(|f| f.eq_ignore_ascii_case(expected))
}

/// Whether the declaration is JSON or uses a JSON structured-syntax suffix.
pub fn is_json(value: &str) -> bool {
	let bare = essence(value);
	bare.eq_ignore_ascii_case(APPLICATION_JSON)
		|| bare
			.rsplit_once('+')
			.is_some_and(|(main, suffix)| main.contains('/') && suffix.eq_ignore_ascii_case("json"))
}

macro_rules! wire_types {
	($($name:ident = $value:literal;)*) => {
		$(#[doc = $value] pub const $name: &str = $value;)*
		/// The same wire vocabulary for the embedded Python notebook kernel, with no second table.
		pub const PYTHON_CONSTANTS: &str = concat!($(stringify!($name), " = ", stringify!($value), "\n",)*);
	};
}

wire_types! {
	TEXT_XML = "text/xml";
	HTTP_TEXT_PLAIN = "text/plain; charset=utf-8";
	HTTP_TEXT_HTML = "text/html; charset=utf-8";
	X_SPECIAL_GNOME_COPIED_FILES = "x-special/gnome-copied-files";
	TEXT_PLAIN_UTF8 = "text/plain;charset=utf-8";
	TEXT_HTML_UTF8 = "text/html;charset=utf-8";
	APPLICATION_EPUB_ZIP = "application/epub+zip";
	APPLICATION_GZIP = "application/gzip";
	APPLICATION_JAVASCRIPT = "application/javascript";
	APPLICATION_JSON = "application/json";
	APPLICATION_JSON5 = "application/json5";
	APPLICATION_JSONC = "application/jsonc";
	APPLICATION_JSONL = "application/jsonl";
	APPLICATION_MANIFEST_JSON = "application/manifest+json";
	APPLICATION_OCTET_STREAM = "application/octet-stream";
	APPLICATION_OEBPS_PACKAGE_XML = "application/oebps-package+xml";
	APPLICATION_PDF = "application/pdf";
	APPLICATION_PGP_ENCRYPTED = "application/pgp-encrypted";
	APPLICATION_PGP_KEYS = "application/pgp-keys";
	APPLICATION_PKCS10 = "application/pkcs10";
	APPLICATION_PKIX_CERT = "application/pkix-cert";
	APPLICATION_TOML = "application/toml";
	APPLICATION_VND_GITHUB_JSON = "application/vnd.github+json";
	APPLICATION_VND_JUPYTER_WIDGET_VIEW_JSON = "application/vnd.jupyter.widget-view+json";
	APPLICATION_VND_OASIS_OPENDOCUMENT_SPREADSHEET = "application/vnd.oasis.opendocument.spreadsheet";
	APPLICATION_VND_OASIS_OPENDOCUMENT_TEXT = "application/vnd.oasis.opendocument.text";
	APPLICATION_VND_PLOTLY_V1_JSON = "application/vnd.plotly.v1+json";
	APPLICATION_X_7Z_COMPRESSED = "application/x-7z-compressed";
	APPLICATION_X_BZIP2 = "application/x-bzip2";
	APPLICATION_X_DTBNCX_XML = "application/x-dtbncx+xml";
	APPLICATION_X_GZIP = "application/x-gzip";
	APPLICATION_X_IPYNB_JSON = "application/x-ipynb+json";
	APPLICATION_X_LZMA = "application/x-lzma";
	APPLICATION_X_NDJSON = "application/x-ndjson";
	APPLICATION_X_PEM_FILE = "application/x-pem-file";
	APPLICATION_X_PKCS12 = "application/x-pkcs12";
	APPLICATION_X_TAR = "application/x-tar";
	APPLICATION_X_WWW_FORM_URLENCODED = "application/x-www-form-urlencoded";
	APPLICATION_X_XAR = "application/x-xar";
	APPLICATION_X_XZ = "application/x-xz";
	APPLICATION_X_YAML = "application/x-yaml";
	APPLICATION_XHTML_XML = "application/xhtml+xml";
	APPLICATION_YAML = "application/yaml";
	APPLICATION_ZIP = "application/zip";
	AUDIO_MP4 = "audio/mp4";
	AUDIO_MPEG = "audio/mpeg";
	AUDIO_OGG = "audio/ogg";
	AUDIO_WAV = "audio/wav";
	FONT_SFNT = "font/sfnt";
	IMAGE_ANY = "image/*";
	IMAGE_APNG = "image/apng";
	IMAGE_BMP = "image/bmp";
	IMAGE_GIF = "image/gif";
	IMAGE_JPEG = "image/jpeg";
	IMAGE_KTX2 = "image/ktx2";
	IMAGE_PNG = "image/png";
	IMAGE_SVG_XML = "image/svg+xml";
	IMAGE_TIFF = "image/tiff";
	IMAGE_VND_MICROSOFT_ICON = "image/vnd.microsoft.icon";
	IMAGE_WEBP = "image/webp";
	INODE_DIRECTORY = "inode/directory";
	MESSAGE_RFC822 = "message/rfc822";
	MODEL_X3D_XML = "model/x3d+xml";
	MULTIPART_ALTERNATIVE = "multipart/alternative";
	MULTIPART_DIGEST = "multipart/digest";
	TEXT_ASCIIDOC = "text/asciidoc";
	TEXT_CSS = "text/css";
	TEXT_CSV = "text/csv";
	TEXT_EVENT_STREAM = "text/event-stream";
	TEXT_HTML = "text/html";
	TEXT_LATEX = "text/latex";
	TEXT_MARKDOWN = "text/markdown";
	TEXT_ORG = "text/org";
	TEXT_PLAIN = "text/plain";
	TEXT_RESTRUCTUREDTEXT = "text/restructuredtext";
	TEXT_URI_LIST = "text/uri-list";
	TEXT_VND_TSP = "text/vnd.tsp";
	TEXT_X_INI = "text/x-ini";
	TEXT_X_JAVA_PROPERTIES = "text/x-java-properties";
	TEXT_X_ORG = "text/x-org";
	TEXT_X_PYTHON = "text/x-python";
	TEXT_X_RST = "text/x-rst";
	TEXT_X_RUST = "text/x-rust";
	TEXT_X_SOURCE = "text/x-source";
	TEXT_YAML = "text/yaml";
	VIDEO_ANY = "video/*";
	VIDEO_MP4 = "video/mp4";
}
