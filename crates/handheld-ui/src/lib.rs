//! Hardware-independent part of the E-Ink handheld firmware ("App Engine").
//!
//! Everything in here is `no_std`, allocation-free and knows nothing about
//! the ESP32-S3: it renders into a [`DisplayBuffer`] and consumes
//! [`SystemEvent`]s. That keeps the launcher/app logic unit-testable on the
//! host (`cargo test` from the workspace root).
//!
//! See PRD FR-3.1 (Menu & App Launcher) and Architecture §3.2 (App trait).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod adpcm;
pub mod app;
pub mod battery;
pub mod blob;
pub mod chat;
pub mod chat_app;
pub mod config;
pub mod convs;
pub mod deck;
pub mod display;
pub mod fast;
pub mod flashcards;
pub mod gemini_app;
pub mod grammar;
pub mod input;
pub mod languages;
pub mod launcher;
pub mod media;
pub mod menu;
pub mod notes;
pub mod notes_app;
pub mod platform;
pub mod poker;
pub mod postflop;
pub mod powiedz;
pub mod proto;
pub mod qr;
pub mod radar;
pub mod refresh;
pub mod remote;
pub mod rozmowa;
pub mod shell;
pub mod srs;
pub mod text;
pub mod time;
pub mod tlumacz;
pub mod today;
pub mod voice;
mod widgets;

pub use app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
pub use display::{DisplayBuffer, HEIGHT, WIDTH};
pub use input::{Button, ButtonTracker, Gesture};
pub use platform::MemoryPlatform;
pub use refresh::RefreshScheduler;
pub use shell::Shell;
