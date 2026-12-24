//! Shared Seamless Apps engine library consumed by Quickmote native apps and CLI.
//!
//! Provides portable platform contracts, application catalog & launch policies, window
//! lifecycle management, independent graphical session adapters, multi-window priority
//! scheduling & hardware encoder pooling, input/clipboard/Game Mode isolation, monitor
//! layouts & OS integration, bounded file transfers & Remote Open With conflict safety,
//! portable workspaces & live handoff, live revocation & Desktop-gated P2P sync, and
//! unattended lock/wake/per-app audio/peripheral management.

#![deny(missing_docs)]

pub mod admin_sync;
pub mod catalog;
pub mod contracts;
pub mod input_clipboard;
pub mod layout_os;
pub mod lifecycle;
pub mod scheduler;
pub mod sessions;
pub mod transfers;
pub mod unattended_peripherals;
pub mod workspaces;
