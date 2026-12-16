//! Native multiplexed remote machine agent and client for Romacs.
//!
//! Replaces GNU TRAMP's shell-scraping PTY loop with a persistent binary RPC
//! protocol (`romacs-remote-proto`) over SSH stdio, direct Tailscale TCP,
//! containers, or an in-process mock transport.
#![forbid(unsafe_code)]
#![expect(clippy::missing_errors_doc, reason = "internal remote client/server crate; RpcError encodes every failure mode")]
#![expect(clippy::must_use_candidate, reason = "internal helpers do not require must_use boilerplate")]
#![expect(clippy::similar_names, reason = "POSIX atime/mtime/ctime and uid/gid pairs follow standard OS naming")]
#![expect(clippy::too_many_arguments, reason = "RPC wrappers mirror Emacs primitive argument lists")]
#![expect(clippy::cast_possible_truncation, reason = "bounded lengths, microsecond RTTs, and line counts fit target integer widths")]

pub mod client;
pub mod server;
mod sys;

/// Zero-dependency Python 3 fallback agent speaking `RMTR` (`Codec::Json`).
pub const FALLBACK_PYTHON_AGENT: &str = include_str!("fallback_agent.py");
