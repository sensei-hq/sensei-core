//! The sensei store: the one data layer. Every query the daemon and its workers
//! run is here (`check-sql-in-layer` holds that); nothing here names the daemon
//! above it (architecture step 9b). The app talks to the daemon, never to this.

pub mod pg_store;
