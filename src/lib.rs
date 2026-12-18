pub mod audio;
pub mod library;
pub mod model;
pub mod online;
pub mod remote;

#[cfg(feature = "server")]
pub mod app;
#[cfg(feature = "server")]
pub mod server;
#[cfg(feature = "server")]
pub mod ui;

#[cfg(feature = "gui")]
pub mod gui;

#[cfg(all(windows, feature = "gui"))]
pub mod mf_audio;
