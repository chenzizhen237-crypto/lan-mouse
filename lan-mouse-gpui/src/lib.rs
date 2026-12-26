//! The GPUI frontend.

mod app;
mod controller;
#[cfg(feature = "demo")]
pub mod demo;
mod layout;
mod link;
#[cfg(target_os = "macos")]
mod macos;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod menu;
mod model;
mod recovery;
mod release_bind;
mod strings;
mod theme;
mod validate;
mod view;

pub use app::{Options, run};
pub use controller::Daemon;
pub use recovery::{DaemonExit, DaemonStatus};
