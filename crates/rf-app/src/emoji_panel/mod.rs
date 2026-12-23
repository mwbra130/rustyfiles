//! The packed data is also tested on hosts without the Windows keyboard layer.

pub(crate) mod data;
mod search;
mod history;
#[cfg(windows)]
mod grid;
#[cfg(windows)]
mod query;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod view;
#[cfg(windows)]
mod tabs;

#[cfg(windows)]
pub(crate) use host::{cancel, key, settings_changed, toggle};
