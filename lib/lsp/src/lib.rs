//! Language Server Protocol (LSP 3.17) client, JSON-RPC 2.0 stdio transport,
//! UTF-8 / UTF-16 position conversion, built-in server registry, and
//! multi-workspace manager.
//!
//! Protocol types, URI helpers, position conversion, and registry configuration
//! compile on every target (including `wasm32`). Process spawning and the
//! running server clients are gated with `#[cfg(native)]`.

#[cfg(native)]
pub mod client;
#[cfg(native)]
pub mod manager;
pub mod position;
pub mod registry;
pub mod rpc;
pub mod semantic;
pub mod types;
pub mod uri;

#[cfg(native)]
pub use client::{LspClient, ServerEvent};
#[cfg(native)]
pub use manager::{InterpreterResolver, LspManager, ManagerEvent, WorkspaceEnvironmentResolver};
pub use registry::WorkspaceEnvironment;
pub use types::{LspConfig, ServerOverride, ServerStatus};

/// Errors returned by LSP operations.
#[derive(Debug, thiserror::Error)]
pub enum LspError {
	/// Language servers are disabled in configuration.
	#[error("language servers are disabled")]
	Disabled,
	/// No language server is configured or installed for this file.
	#[error("no language server available for {0}")]
	NoServer(String),
	/// Failed to spawn the language server process.
	#[error("failed to spawn language server `{command}`: {source}")]
	Spawn {
		/// Command attempted.
		command: String,
		/// Underlying OS error.
		#[source]
		source:  std::io::Error,
	},
	/// The process could not complete its initialize handshake.
	#[error("could not initialize `{server}`: {detail}")]
	Initialize {
		/// Server name.
		server: String,
		/// Protocol failure, including recent stderr when available.
		detail: String,
	},
	/// Transport I/O error.
	#[error("transport I/O error: {0}")]
	Io(#[from] std::io::Error),
	/// JSON serialization or deserialization error.
	#[error("JSON error: {0}")]
	Json(#[from] serde_json::Error),
	/// Server returned a JSON-RPC error response.
	#[error("server error ({code}): {message}")]
	Rpc {
		/// JSON-RPC error code.
		code:    i64,
		/// Server-supplied message.
		message: String,
	},
	/// The request was canceled before a response arrived.
	#[error("request canceled")]
	Canceled,
	/// The server closed or stopped before answering.
	#[error("language server closed")]
	Closed,
	/// The request timed out waiting for the server.
	#[error("language server request timed out")]
	Timeout,
	/// The server does not support the requested capability.
	#[error("language server does not support {0}")]
	Unsupported(&'static str),
	/// Invalid URI or file path.
	#[error("invalid URI: {0}")]
	InvalidUri(String),
}
