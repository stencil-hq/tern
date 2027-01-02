//! Where agy compacts a conversation by itself. Its ACP server only reports the
//! model's whole window, which a chat never gets to fill.

use std::{path::Path, time::Duration};

use flume::Receiver;
use prost::Message;
use stencil_thread::{Builder, Qos, Wake};

use super::{history, uuid};

/// A request to the model (`gen_metadata.data`), as far as Tern reads it.
#[derive(Clone, PartialEq, Message)]
struct Request {
	#[prost(message, optional, tag = "1")]
	chat: Option<Chat>,
}

#[derive(Clone, PartialEq, Message)]
struct Chat {
	#[prost(message, optional, tag = "9")]
	start: Option<Start>,
}

#[derive(Clone, PartialEq, Message)]
struct Start {
	#[prost(message, optional, tag = "10")]
	context: Option<Context>,
}

#[derive(Clone, PartialEq, Message)]
struct Context {
	#[prost(uint64, tag = "4")]
	max_tokens: u64,
}

/// Reads the tokens at which agy compacts conversation `session` on a worker,
/// which sends nothing if agy has no request of it yet.
pub fn read(home: &Path, session: &str, wake: Wake) -> Option<Receiver<u64>> {
	if !uuid(session) {
		return None;
	}
	let (home, session) = (home.to_owned(), session.to_owned());
	let (tx, limit) = flume::bounded(1);
	Builder::new("acp-agy-limit", Qos::User)
		.spawn(move || {
			if let Some(tokens) = compacts_at(&home, &session) {
				let _ = tx.send(tokens);
				wake.wake();
			}
		})
		.ok()?;
	Some(limit)
}

/// The tokens at which agy compacts conversation `session`: its server's
/// default, or the user's `AGY_CLI_AUTO_COMPACT_OVERRIDE`. agy keeps it with
/// each request.
fn compacts_at(home: &Path, session: &str) -> Option<u64> {
	let conn = history::open(home, session, Duration::from_secs(1)).ok()?;
	let request = conn
		.query_row("SELECT data FROM gen_metadata ORDER BY idx DESC LIMIT 1", [], |row| {
			Ok(Request::decode(row.get_ref(0)?.as_blob()?))
		})
		.ok()?
		.ok()?;
	Some(request.chat?.start?.context?.max_tokens).filter(|&tokens| tokens > 0)
}

#[cfg(test)]
pub mod tests {
	use std::fs;

	use rusqlite::Connection;

	use super::*;

	pub const SESSION: &str = "11111111-1111-4111-8111-111111111111";

	/// Adds a request to agy's database of [`SESSION`] under `home`, made when
	/// agy would compact it at `tokens`.
	pub fn request(home: &Path, tokens: u64) {
		let dir = home.join(".gemini/antigravity-cli/conversations");
		fs::create_dir_all(&dir).unwrap();
		let db = Connection::open(dir.join(format!("{SESSION}.db"))).unwrap();
		db.execute_batch(
			"CREATE TABLE IF NOT EXISTS gen_metadata(idx INTEGER PRIMARY KEY, data BLOB)",
		)
		.unwrap();
		let context = Some(Context { max_tokens: tokens });
		let request = Request { chat: Some(Chat { start: Some(Start { context }) }) };
		db.execute("INSERT INTO gen_metadata(data) VALUES (?1)", [request.encode_to_vec()])
			.unwrap();
	}

	#[test]
	fn the_latest_request_says_where_agy_compacts() {
		let home = tempfile::tempdir().unwrap();
		let home = home.path();
		assert_eq!(compacts_at(home, SESSION), None, "no database yet");
		for (tokens, limit) in [(512_000, Some(512_000)), (750_000, Some(750_000)), (0, None)] {
			request(home, tokens);
			assert_eq!(compacts_at(home, SESSION), limit);
		}
		assert_eq!(compacts_at(home, "../conversation_summaries"), None);
	}
}
