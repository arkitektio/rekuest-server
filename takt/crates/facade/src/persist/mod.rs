//! What the agent protocol persists (`facade/persist/`).

pub mod caller_ops;
pub mod leases;
pub mod positions;
pub mod reconcile;
pub mod reports;
pub mod state;
pub mod transitions;

/// Why persisting a frame did not happen.
#[derive(Debug, thiserror::Error)]
pub enum PersistError {
    /// Refused on purpose: an unknown state, another agent's task, a duplicate revision, bad
    /// input (the Python side's `ValueError`, `LookupError`, `ObjectDoesNotExist`,
    /// `IntegrityError`). Logged; a numbered frame counts as handled.
    #[error("{0}")]
    Refused(String),
    /// The database will never take what the frame carries (too long, a character it has no
    /// place for): sent again, it fails again. The task it is about ends with it
    /// (`message_router`).
    #[error("cannot be stored: {0}")]
    Unstorable(String),
    /// Anything else (the database is down): a numbered frame is released for its resend.
    #[error("database: {0}")]
    Database(sqlx::Error),
}

impl From<sqlx::Error> for PersistError {
    fn from(e: sqlx::Error) -> Self {
        match &e {
            sqlx::Error::RowNotFound => PersistError::Refused("not found".into()),
            sqlx::Error::Database(db) if is_constraint(&e) => {
                PersistError::Refused(db.message().to_owned())
            }
            sqlx::Error::Database(db) if is_unstorable(&e) => {
                PersistError::Unstorable(db.message().to_owned())
            }
            _ => PersistError::Database(e),
        }
    }
}

/// The class of a Postgres error (the first two characters of its SQLSTATE).
fn is_of_class(e: &sqlx::Error, classes: &[&str]) -> bool {
    e.as_database_error()
        .and_then(|db| db.code())
        .is_some_and(|code| classes.iter().any(|class| code.starts_with(class)))
}

/// A constraint said no (class 23).
pub fn is_constraint(e: &sqlx::Error) -> bool {
    is_of_class(e, &["23"])
}

/// The value itself was refused (22: data exception, 54: a limit of the database): the same
/// value is refused every time.
pub fn is_unstorable(e: &sqlx::Error) -> bool {
    is_of_class(e, &["22", "54"])
}

/// How many characters of text an event keeps (`TaskEvent.message`, `Task.latest_message`).
pub const TEXT_MAX: usize = 30_000;

/// An agent's text as the database takes it: a NUL (Postgres has none) replaced, and what is
/// over [`TEXT_MAX`] cut, saying so. A log line is never worth a task.
pub fn storable_text(text: &str) -> std::borrow::Cow<'_, str> {
    let length = text.chars().count();
    if length <= TEXT_MAX && !text.contains('\0') {
        return text.into();
    }
    let text = text.replace('\0', "\u{FFFD}");
    if length <= TEXT_MAX {
        return text.into();
    }
    const ROOM: usize = 60; // for the note
    let kept: String = text.chars().take(TEXT_MAX - ROOM).collect();
    format!("{kept}… [{} characters cut]", length - (TEXT_MAX - ROOM)).into()
}

pub type PersistResult<T> = Result<T, PersistError>;

/// Why a frame projected inside a transaction of its caller's did not go through.
///
/// Unlike [`PersistError`], a database error stays one: after it the transaction is lost,
/// whatever the error was, and only whoever owns the transaction can decide what that means
/// for the frames it held.
#[derive(Debug, thiserror::Error)]
pub enum InTxError {
    /// Refused on purpose, before anything was written: the transaction goes on, and a numbered
    /// frame counts as handled.
    #[error("{0}")]
    Refused(String),
    #[error("database: {0}")]
    Database(#[from] sqlx::Error),
}

impl From<InTxError> for PersistError {
    fn from(e: InTxError) -> Self {
        match e {
            InTxError::Refused(reason) => PersistError::Refused(reason),
            InTxError::Database(e) => e.into(),
        }
    }
}

pub type InTxResult<T> = Result<T, InTxError>;

/// What a projection inside a transaction leaves to do once that transaction is committed:
/// telling whoever follows. Never before: a subscriber told of a row reads it at once.
#[derive(Debug, Clone, PartialEq)]
pub enum After {
    /// A task event was recorded (`signals::task_event_created`).
    Event(i64),
    /// A `PROGRESS` was recorded: fanned out at most once per interval (`progress_gate`).
    Progress { task: i64, event: i64 },
    /// A task's row changed (`signals::task_saved`).
    TaskSaved(i64),
    /// A patch was recorded (`signals::patch_created`).
    Patch(i64),
    /// An agent's locks changed (`signals::agent_saved`).
    AgentSaved(i64),
    /// A command was queued for an agent (`agent_queue::wake`).
    Wake(i64),
}

/// Tell whoever follows, in the order things were written.
pub async fn run_after(ctx: &crate::context::Context, after: Vec<After>) {
    for step in after {
        match step {
            After::Event(event) => crate::signals::task_event_created(ctx, event).await,
            After::Progress { task, event } => {
                crate::progress_gate::progress_recorded(ctx, task, event).await
            }
            After::TaskSaved(task) => crate::signals::task_saved(ctx, task, false).await,
            After::Patch(patch) => crate::signals::patch_created(ctx, patch).await,
            After::AgentSaved(agent) => crate::signals::agent_saved(ctx, agent, false).await,
            After::Wake(agent) => crate::consumers::agent_queue::wake(ctx, agent).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_cut_to_what_fits_and_says_so() {
        assert_eq!(storable_text("a\0b"), "a\u{FFFD}b");
        let fits = "ä".repeat(TEXT_MAX);
        assert_eq!(storable_text(&fits), fits);
        let cut = storable_text(&"ä".repeat(TEXT_MAX + 1)).into_owned();
        assert!(cut.chars().count() <= TEXT_MAX);
        assert!(cut.ends_with("… [61 characters cut]"), "{cut:.0}");
    }
}
