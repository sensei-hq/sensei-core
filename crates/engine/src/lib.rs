//! The sensei engine: everything the daemon runs below its HTTP API — the
//! domain services, the background workers, the gateway's setup, and the pure
//! modules they share. It is private (`sensei-core`); the public shell
//! (`senseid`) is the API and the entry point, which call into it
//! (architecture step 9c). It names nothing above it: the crate boundary makes
//! that a compile error.

pub mod analysis;
pub mod architecture;
pub mod assistants;
pub mod auth_mode;
pub mod builds_volume;
pub mod checker;
pub mod code_read;
pub mod code_tree;
pub mod collective;
pub mod cost;
pub mod deployments;
pub mod dojo;
pub mod dojo_client;
pub mod dora;
pub mod engine_boot;
pub mod federation;
pub mod gateway_keys;
pub mod gateway_routers;
pub mod gateway_setup;
pub mod git_identity;
pub mod http;
pub mod insights;
pub mod installer;
pub mod instruments;
pub mod materialize;
pub mod maturity;
pub mod memory_slot;
pub mod model_provision;
pub mod net;
pub mod notifications;
pub mod observatory_home;
pub mod pattern_recognise;
pub mod plan_graph;
pub mod planner;
pub mod ranking;
pub mod relay_drivers;
pub mod resolution;
pub mod review;
pub mod run_drive;
pub mod run_limits;
pub mod run_watchdog;
pub mod sdlc;
pub mod shutdown;
pub mod skill_gaps;
pub mod skill_profile;
pub mod target_eval;
pub mod targets;
pub mod tasks;
pub mod toggles;
pub mod tool_discovery;
pub mod tracker;
pub mod transcript;
pub mod watcher;
pub mod workflow_actions;
pub mod workspace_overview;
