//! AutoKeyLight: ambient-light driven keyboard backlight control.
//!
//! The crate is layered so each part can be tested alone: [`engine`] decides
//! (pure, no I/O, time passed in), [`keyboard`], [`sensor`] and [`session`]
//! touch hardware behind small traits, [`controller`] connects them, and
//! [`daemon`] supplies the real clock, buses and event loop.

pub mod announcements;
pub mod bus;
pub mod config;
pub mod controller;
pub mod daemon;
pub mod engine;
pub mod fault;
pub mod glow;
pub mod keyboard;
pub mod sensor;
pub mod session;
pub mod status;
