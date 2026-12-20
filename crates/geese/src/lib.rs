//! Geese: a self-hosted personal assistant built on FastATP.
//!
//! Every peer in an install runs this one crate, as the one `geese` binary:
//! the user's own peer (which is the concierge too), a service peer in
//! front of each MCP server, and a model peer. What a process is comes from its configuration.
//!
//! The rules the design keeps are in `AGENTS.md` at the root of the
//! repository. The short form: a model only proposes, a tool call is a
//! signed record written for a service only if the user's rules allow it, and a
//! service's token never leaves the one container that uses it.

pub mod archive;
pub mod clock;
pub mod concierge;
pub mod config;
pub mod connect;
pub mod custody;
pub mod dashboard;
pub mod door;
pub mod gate;
pub mod host;
pub mod identity;
pub mod inference;
pub mod mcp;
pub mod page;
pub mod peer;
pub mod records;
pub mod registry;
pub mod rules;
pub mod serve;
pub mod service;
pub mod shelf;
pub mod tunnel;
pub mod user;
pub mod userspace;
pub mod watch;

/// The namespace of every record type Geese defines, in every install.
///
/// It names the project's record shapes, the way a file format has a name.
/// It is never resolved, and it says nothing about who a peer is: a peer's
/// identity is its own key.
pub const NAMESPACE: &str = "here.geese";
