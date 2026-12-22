//! The agent-protocol app: the Rust twin of the Python server's `facade/`.
//!
//! Modules keep their Python names (`facade/codes.py` is [`codes`], `facade/liveness.py` is
//! [`liveness`], …), so a behaviour can be looked up on either side by the same path. Only
//! the agent protocol lives here; GraphQL and subscriptions stay in Python.

pub mod backend;
pub mod bookings;
pub mod caller_context;
pub mod caller_events;
pub mod carry;
pub mod catalog_validation;
pub mod channel_events;
pub mod channels;
pub mod clock;
pub mod codes;
pub mod consumers;
pub mod context;
pub mod deletion;
pub mod demands;
pub mod descriptors;
pub mod drawers;
pub mod embeddings;
pub mod fit;
pub mod guards;
pub mod halfway;
pub mod higher_order;
pub mod holds;
pub mod hooks;
pub mod http_intake;
pub mod human;
pub mod inference;
pub mod inquiry;
pub mod live_implementations;
pub mod liveness;
pub mod locks;
pub mod message_router;
pub mod messages;
pub mod mutations;
pub mod persist;
pub mod place_requires;
pub mod probes;
pub mod progress_gate;
pub mod protocol;
pub mod provenance;
pub mod reach;
pub mod reaper;
pub mod redis_keys;
pub mod registration;
pub mod registration_lock;
pub mod reminders;
pub mod removal;
pub mod retention;
pub mod routes;
pub mod schedule_notices;
pub mod schedules;
pub mod scheduling;
pub mod schema;
pub mod service_trust;
pub mod session;
pub mod settings;
pub mod signal_intake;
pub mod signals;
pub mod state_now;
pub mod state_requires;
pub mod takeover;
pub mod task_bloks;
pub mod task_triggers;
pub mod teaching;
pub mod things;
pub mod timing;
pub mod trace;
pub mod transport;
pub mod triggers;
pub mod unique;
pub mod upkeep;

pub use context::Context;
