//! The LLM gateway's setup: building it from the database's configuration
//! (`config_loader`), starting it with the Keychain's keys (`init`), the
//! embedded engines it can register (`embedded`), and provisioning the local
//! models it serves (`provisioning`). No part of the HTTP API: the daemon's
//! entry point, the API and the workers all use it. The provisioning HTTP
//! handlers stay in `api::handlers::model_provisioning`.

pub mod config_loader;
pub mod embedded;
pub mod init;
// On-demand model provisioning (sensei-owned; downloads via the Ollama registry,
// not the gateway's HF puller — gateway#5). The `ModelProvisioning` type compiles
// in every build (so `SharedState` can carry it unconditionally); it is only
// CONSTRUCTED + wired in an `embedded-llama-cpp` build (see `gateway_setup::init`).
pub mod provisioning;
