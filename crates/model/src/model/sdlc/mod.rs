//! SDLC's pure half: command classification, framework detection, derived
//! signals, settings, and the ticket and replay types. The figures that
//! read the store are in [`crate::sdlc`].

pub mod classify;
pub mod framework;
pub mod replay;
pub mod settings;
pub mod signals;
pub mod stages;
pub mod ticket;
