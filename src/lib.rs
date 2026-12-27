// Sample and byte groups read more clearly this way.
#![allow(clippy::chunks_exact_to_as_chunks)]

pub mod app;
pub mod audio;
pub mod cli;
mod clip;
mod clipboard;
pub mod config;
mod desk;
pub mod edge;
pub mod files;
mod input;
pub mod ipc;
pub mod keymap;
pub mod log;
pub mod net;
#[cfg(windows)]
mod picture;
pub mod platform;
#[cfg(all(feature = "sim", windows))]
mod sim;
mod tray;
