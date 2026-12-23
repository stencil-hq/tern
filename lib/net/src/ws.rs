//! Reading, writing, and closing WebSocket streams as futures.
//!
//! `tokio_websockets` streams are a `Stream` and a `Sink`; these spare a
//! dependency on `futures-util` for the calls a client or relay makes.

use std::{future::poll_fn, pin::Pin};

use futures_core::Stream as _;
use futures_sink::Sink as _;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_websockets::{Error, Message, WebSocketStream};

/// The next message from `ws`; `None` once it closed. Cancel-safe: a
/// message half read stays in the stream.
pub async fn next<S>(ws: &mut WebSocketStream<S>) -> Option<Result<Message, Error>>
where
	S: AsyncRead + AsyncWrite + Unpin,
{
	poll_fn(|cx| Pin::new(&mut *ws).poll_next(cx)).await
}

/// Sends `message` on `ws` and flushes it.
///
/// # Errors
/// When the stream fails or is closed.
pub async fn send<S>(ws: &mut WebSocketStream<S>, message: Message) -> Result<(), Error>
where
	S: AsyncRead + AsyncWrite + Unpin,
{
	poll_fn(|cx| Pin::new(&mut *ws).poll_ready(cx)).await?;
	Pin::new(&mut *ws).start_send(message)?;
	poll_fn(|cx| Pin::new(&mut *ws).poll_flush(cx)).await
}

/// Closes `ws` cleanly.
///
/// # Errors
/// When the stream fails while closing.
pub async fn close<S>(ws: &mut WebSocketStream<S>) -> Result<(), Error>
where
	S: AsyncRead + AsyncWrite + Unpin,
{
	poll_fn(|cx| Pin::new(&mut *ws).poll_close(cx)).await
}
