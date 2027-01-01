pub mod catalog;
#[cfg(windows)]
pub mod desktop;
#[cfg(windows)]
mod discord;
pub mod formats;
pub mod matching;
#[cfg(windows)]
pub mod player;
#[cfg(windows)]
pub mod recordings;
#[cfg(windows)]
pub mod session;
pub mod shuffle;
pub mod source;
pub mod spotify;
pub mod spotify_auth;
#[cfg(windows)]
pub mod spotify_public;
pub mod store;
#[cfg(windows)]
pub mod ui;
#[cfg(windows)]
pub mod windows_host;
