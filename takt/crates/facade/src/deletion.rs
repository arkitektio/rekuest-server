//! Django's delete collector, for the rows a registration or a delete removes.
//!
//! Every foreign key in the schema is `NO ACTION DEFERRABLE INITIALLY DEFERRED`: Django emulates
//! `on_delete` in Python, walking the relations before it deletes. Rust bypasses that, so the
//! walk is written out here, relation by relation, from the models' `on_delete` (CASCADE deletes,
//! SET_NULL nulls, PROTECT refuses). Constraints are deferred, so the order of the statements
//! within the transaction does not matter; only that nothing dangles at commit.
//!
//! Only `Implementation` has a `post_delete` receiver among what is deleted here; its rows are
//! returned so the caller can publish after commit.

use sqlx::PgConnection;

type Ids = Vec<i64>;

/// A deleted implementation, as `implementation_post_del` needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeletedImplementation {
    pub id: i64,
    pub agent_id: i64,
}

/// `models.ProtectedError`: a PROTECT relation still points at a row about to go.
#[derive(Debug, thiserror::Error)]
pub enum DeleteError {
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error("Cannot delete some instances of model 'Implementation' because they are referenced through protected foreign keys: 'ResolvedDependency.implementation'.")]
    Protected,
}

async fn ids(conn: &mut PgConnection, sql: &str, bind: &[i64]) -> Result<Ids, sqlx::Error> {
    sqlx::query_scalar(sql).bind(bind).fetch_all(conn).await
}

async fn exec(conn: &mut PgConnection, sql: &str, bind: &[i64]) -> Result<(), sqlx::Error> {
    sqlx::query(sql).bind(bind).execute(conn).await?;
    Ok(())
}

/// Tasks and everything below them: children and root-descendants (CASCADE), events,
/// instructs and patches (CASCADE); locks held, signals caused and blok revisions written are released (SET_NULL).
pub async fn delete_tasks(conn: &mut PgConnection, tasks: &[i64]) -> Result<(), sqlx::Error> {
    if tasks.is_empty() {
        return Ok(());
    }
    let all = ids(
        conn,
        "WITH RECURSIVE doomed(id) AS (
             SELECT unnest($1::bigint[])
             UNION
             SELECT t.id FROM facade_task t JOIN doomed d ON t.parent_id = d.id OR t.root_id = d.id
         ) SELECT id FROM doomed",
        tasks,
    )
    .await?;
    exec(
        conn,
        "UPDATE facade_lock SET hold_by_id = NULL WHERE hold_by_id = ANY($1)",
        &all,
    )
    .await?;
    delete_task_history(conn, &all).await?;
    exec(
        conn,
        "UPDATE facade_signal SET causing_task_id = NULL WHERE causing_task_id = ANY($1)",
        &all,
    )
    .await?;
    // The firing log outlives the run it created: it keeps saying the trigger fired.
    exec(
        conn,
        "UPDATE facade_firing SET task_id = NULL WHERE task_id = ANY($1)",
        &all,
    )
    .await?;
    // A blok revision outlives the task that wrote it: it keeps its content and its author.
    exec(
        conn,
        "UPDATE facade_blokrevision SET task_id = NULL WHERE task_id = ANY($1)",
        &all,
    )
    .await?;
    exec(
        conn,
        "UPDATE facade_occupancy SET task_id = NULL WHERE task_id = ANY($1)",
        &all,
    )
    .await?;
    exec(
        conn,
        "UPDATE facade_placement SET state_task_id = NULL WHERE state_task_id = ANY($1)",
        &all,
    )
    .await?;
    delete_task_bloks(conn, &all).await?;
    exec(conn, "DELETE FROM facade_task WHERE id = ANY($1)", &all).await
}

/// What was recorded of tasks: their events, instructs and patches, and what still waits for an
/// agent about them.
async fn delete_task_history(conn: &mut PgConnection, tasks: &[i64]) -> Result<(), sqlx::Error> {
    for statement in [
        "DELETE FROM facade_command WHERE task = ANY($1)",
        "DELETE FROM facade_taskevent WHERE task_id = ANY($1) OR delegated_to_id = ANY($1)",
        "DELETE FROM facade_taskinstruct WHERE task_id = ANY($1)",
        "DELETE FROM facade_patch WHERE task_id = ANY($1)",
    ] {
        exec(conn, statement, tasks).await?;
    }
    Ok(())
}

/// Ephemeral tasks and what is below them, except the rows of those that returned a stored
/// structure and of their callers: the data names the task it came from. Those lose their
/// history.
pub async fn prune_tasks(conn: &mut PgConnection, tops: &[i64]) -> Result<(), sqlx::Error> {
    let tree: Vec<(i64, bool)> = sqlx::query_as(
        "WITH RECURSIVE tree(id, parent_id, action_id) AS (
             SELECT id, NULL::bigint, action_id FROM facade_task WHERE id = ANY($1)
             UNION
             SELECT t.id, t.parent_id, t.action_id FROM facade_task t JOIN tree ON t.parent_id = tree.id
         ), kept(id, parent_id) AS (
             SELECT tree.id, tree.parent_id FROM tree JOIN facade_action a ON a.id = tree.action_id
              WHERE jsonb_path_exists(a.returns, '$.** ? (@.kind == \"STRUCTURE\")')
                AND EXISTS (SELECT 1 FROM facade_taskevent e
                             WHERE e.task_id = tree.id AND e.kind = 'YIELD')
             UNION
             SELECT tree.id, tree.parent_id FROM tree JOIN kept ON tree.id = kept.parent_id
         ) SELECT id, id IN (SELECT id FROM kept) FROM tree",
    )
    .bind(tops)
    .fetch_all(&mut *conn)
    .await?;
    let (kept, gone): (Vec<_>, Vec<_>) = tree.into_iter().partition(|(_, kept)| *kept);
    let [kept, gone] =
        [kept, gone].map(|tasks| tasks.into_iter().map(|(id, _)| id).collect::<Ids>());
    delete_tasks(conn, &gone).await?;
    delete_task_history(conn, &kept).await
}

/// What tasks showed (CASCADE on `owner_task`): their materializations, and the bloks made from
/// their BSX with everything below them (dependencies, arg ports, revisions, any other
/// materialization of one).
async fn delete_task_bloks(conn: &mut PgConnection, tasks: &[i64]) -> Result<(), sqlx::Error> {
    let owned = ids(
        conn,
        "SELECT id FROM facade_blok WHERE owner_task_id = ANY($1)",
        tasks,
    )
    .await?;
    let mut shown = ids(
        conn,
        "SELECT id FROM facade_materializedblok WHERE owner_task_id = ANY($1)",
        tasks,
    )
    .await?;
    shown.extend(
        ids(
            conn,
            "SELECT id FROM facade_materializedblok WHERE blok_id = ANY($1)",
            &owned,
        )
        .await?,
    );
    shown.sort_unstable();
    shown.dedup();
    delete_materialized_bloks(conn, &shown).await?;
    if owned.is_empty() {
        return Ok(());
    }
    let dependencies = ids(
        conn,
        "SELECT id FROM facade_blokdependency WHERE blok_id = ANY($1)",
        &owned,
    )
    .await?;
    delete_blok_dependencies(conn, &dependencies).await?;
    for statement in [
        "UPDATE facade_blok SET head_id = NULL WHERE id = ANY($1)",
        "DELETE FROM facade_blokrevision WHERE blok_id = ANY($1)",
        "DELETE FROM facade_blokargport WHERE blok_id = ANY($1)",
        "DELETE FROM facade_blok WHERE id = ANY($1)",
    ] {
        exec(conn, statement, &owned).await?;
    }
    Ok(())
}

/// Resolutions: their tasks and resolved dependencies (CASCADE).
async fn delete_resolutions(
    conn: &mut PgConnection,
    resolutions: &[i64],
) -> Result<(), sqlx::Error> {
    if resolutions.is_empty() {
        return Ok(());
    }
    let tasks = ids(
        conn,
        "SELECT id FROM facade_task WHERE resolution_id = ANY($1)",
        resolutions,
    )
    .await?;
    delete_tasks(conn, &tasks).await?;
    exec(
        conn,
        "DELETE FROM facade_resolveddependency WHERE resolution_id = ANY($1) OR down_stream_resolution_id = ANY($1)",
        resolutions,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_resolution WHERE id = ANY($1)",
        resolutions,
    )
    .await
}

/// Dependencies; a resolved dependency that chose for one keeps its choice, unlinked (SET_NULL).
pub async fn delete_dependencies(
    conn: &mut PgConnection,
    dependencies: &[i64],
) -> Result<(), sqlx::Error> {
    if dependencies.is_empty() {
        return Ok(());
    }
    exec(
        conn,
        "UPDATE facade_resolveddependency SET dependency_id = NULL WHERE dependency_id = ANY($1)",
        dependencies,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_dependency WHERE id = ANY($1)",
        dependencies,
    )
    .await
}

/// Implementations, refused while a resolved dependency outside this cascade still points at one
/// (PROTECT). Returns what was deleted, for `implementation_post_del`.
pub async fn delete_implementations(
    conn: &mut PgConnection,
    implementations: &[i64],
) -> Result<Vec<DeletedImplementation>, DeleteError> {
    if implementations.is_empty() {
        return Ok(vec![]);
    }
    let resolutions = ids(
        conn,
        "SELECT id FROM facade_resolution WHERE implementation_id = ANY($1)",
        implementations,
    )
    .await?;
    let protected: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM facade_resolveddependency
                         WHERE implementation_id = ANY($1)
                           AND NOT (resolution_id = ANY($2)
                                    OR coalesce(down_stream_resolution_id = ANY($2), false)))",
    )
    .bind(implementations)
    .bind(&resolutions)
    .fetch_one(&mut *conn)
    .await?;
    if protected {
        return Err(DeleteError::Protected);
    }
    delete_resolutions(conn, &resolutions).await?;
    exec(
        conn,
        "UPDATE facade_task SET implementation_id = NULL WHERE implementation_id = ANY($1)",
        implementations,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_shortcut WHERE implementation_id = ANY($1)",
        implementations,
    )
    .await?;
    // Its declared asks and informs let go of their bloks, which go once nothing holds or shows them.
    let asked = ids(
        conn,
        "SELECT blok_id FROM facade_implementationinteraction WHERE implementation_id = ANY($1)",
        implementations,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_implementationinteraction WHERE implementation_id = ANY($1)",
        implementations,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_implementationfit WHERE implementation_id = ANY($1)",
        implementations,
    )
    .await?;
    gc_action_bloks(conn, &asked).await?;
    let dependencies = ids(
        conn,
        "SELECT id FROM facade_dependency WHERE implementation_id = ANY($1)",
        implementations,
    )
    .await?;
    delete_dependencies(conn, &dependencies).await?;
    exec(
        conn,
        "UPDATE facade_implementation SET higher_order_for_id = NULL WHERE higher_order_for_id = ANY($1) AND NOT id = ANY($1)",
        implementations,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_testresult WHERE implementation_id = ANY($1) OR tester_id = ANY($1)",
        implementations,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_implementation_manipulates WHERE implementation_id = ANY($1)",
        implementations,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_implementation_required_locks WHERE implementation_id = ANY($1)",
        implementations,
    )
    .await?;
    let deleted: Vec<(i64, i64)> = sqlx::query_as(
        "DELETE FROM facade_implementation WHERE id = ANY($1) RETURNING id, agent_id",
    )
    .bind(implementations)
    .fetch_all(&mut *conn)
    .await?;
    Ok(deleted
        .into_iter()
        .map(|(id, agent_id)| DeletedImplementation { id, agent_id })
        .collect())
}

/// Actions: ports, schedules, triggers, tasks, shortcuts, implementations and test cases
/// (CASCADE), and their many-to-many rows.
pub async fn delete_actions(
    conn: &mut PgConnection,
    actions: &[i64],
) -> Result<Vec<DeletedImplementation>, DeleteError> {
    if actions.is_empty() {
        return Ok(vec![]);
    }
    let tasks = ids(
        conn,
        "SELECT id FROM facade_task WHERE action_id = ANY($1)",
        actions,
    )
    .await?;
    delete_tasks(conn, &tasks).await?;
    let implementations = ids(
        conn,
        "SELECT id FROM facade_implementation WHERE action_id = ANY($1)",
        actions,
    )
    .await?;
    let deleted = delete_implementations(conn, &implementations).await?;
    exec(
        conn,
        "DELETE FROM facade_argport WHERE action_id = ANY($1)",
        actions,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_returnport WHERE action_id = ANY($1)",
        actions,
    )
    .await?;
    exec(
        conn,
        "UPDATE facade_task SET schedule_id = NULL WHERE schedule_id IN (SELECT id FROM facade_schedule WHERE action_id = ANY($1))",
        actions,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_schedule WHERE action_id = ANY($1)",
        actions,
    )
    .await?;
    exec(
        conn,
        "UPDATE facade_task SET trigger_id = NULL WHERE trigger_id IN (SELECT id FROM facade_trigger WHERE action_id = ANY($1))",
        actions,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_firing WHERE trigger_id IN (SELECT id FROM facade_trigger WHERE action_id = ANY($1))",
        actions,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_trigger WHERE action_id = ANY($1)",
        actions,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_shortcut WHERE action_id = ANY($1)",
        actions,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_testresult WHERE case_id IN (SELECT id FROM facade_testcase WHERE action_id = ANY($1) OR tester_id = ANY($1))",
        actions,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_testcase WHERE action_id = ANY($1) OR tester_id = ANY($1)",
        actions,
    )
    .await?;
    exec(conn, "DELETE FROM facade_action_is_test_for WHERE from_action_id = ANY($1) OR to_action_id = ANY($1)", actions).await?;
    exec(
        conn,
        "DELETE FROM facade_action_collections WHERE action_id = ANY($1)",
        actions,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_action_protocols WHERE action_id = ANY($1)",
        actions,
    )
    .await?;
    // Their own bloks (CASCADE), and the bloks no other action holds then.
    let held = ids(
        conn,
        "DELETE FROM facade_actionblok WHERE action_id = ANY($1) RETURNING blok_id",
        actions,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_action WHERE id = ANY($1)",
        actions,
    )
    .await?;
    gc_action_bloks(conn, &held).await?;
    Ok(deleted)
}

/// States: their patches and snapshots (CASCADE) and the implementations' `manipulates` rows.
pub async fn delete_states(conn: &mut PgConnection, states: &[i64]) -> Result<(), sqlx::Error> {
    if states.is_empty() {
        return Ok(());
    }
    exec(
        conn,
        "DELETE FROM facade_patch WHERE state_id = ANY($1)",
        states,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_snapshot WHERE state_id = ANY($1)",
        states,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_implementation_manipulates WHERE state_id = ANY($1)",
        states,
    )
    .await?;
    exec(conn, "DELETE FROM facade_state WHERE id = ANY($1)", states).await
}

/// Blok dependencies: the mappings bound to them keep their row, unbound (SET_NULL).
pub async fn delete_blok_dependencies(
    conn: &mut PgConnection,
    dependencies: &[i64],
) -> Result<(), sqlx::Error> {
    if dependencies.is_empty() {
        return Ok(());
    }
    exec(
        conn,
        "UPDATE facade_blokagentmapping SET dependency_id = NULL WHERE dependency_id = ANY($1)",
        dependencies,
    )
    .await?;
    exec(
        conn,
        "DELETE FROM facade_blokdependency WHERE id = ANY($1)",
        dependencies,
    )
    .await
}

/// Materialized bloks with their space (blok) and agent placements and agent mappings (CASCADE).
pub async fn delete_materialized_bloks(
    conn: &mut PgConnection,
    materialized: &[i64],
) -> Result<(), sqlx::Error> {
    if materialized.is_empty() {
        return Ok(());
    }
    for statement in [
        "DELETE FROM facade_blokagentmapping WHERE materialized_blok_id = ANY($1)",
        "DELETE FROM facade_materializedblok WHERE id = ANY($1)",
    ] {
        exec(conn, statement, materialized).await?;
    }
    Ok(())
}

/// Of `candidates`, the provided bloks no agent's slot holds any more, with their dependencies
/// and arg port rows (CASCADE); implementations drawn by one lose their logo (SET_NULL), and an action drawn by one
/// takes the logo of its implementation most recently registered with another, as registration
/// picks it. Custom bloks are a user's and are never collected.
pub async fn gc_provided_bloks(
    conn: &mut PgConnection,
    candidates: &[i64],
) -> Result<(), sqlx::Error> {
    if candidates.is_empty() {
        return Ok(());
    }
    // An action's own blok has no slot either: its actions hold it ([`gc_action_bloks`]).
    let orphans = ids(
        conn,
        "SELECT b.id FROM facade_blok b
          WHERE b.id = ANY($1) AND b.app_id IS NOT NULL AND NOT b.held_by_action
            AND NOT EXISTS (SELECT 1 FROM facade_materializedblok m WHERE m.blok_id = b.id)",
        candidates,
    )
    .await?;
    if orphans.is_empty() {
        return Ok(());
    }
    let dependencies = ids(
        conn,
        "SELECT id FROM facade_blokdependency WHERE blok_id = ANY($1)",
        &orphans,
    )
    .await?;
    delete_blok_dependencies(conn, &dependencies).await?;
    for statement in [
        "UPDATE facade_implementation SET logo_id = NULL WHERE logo_id = ANY($1)",
        "UPDATE facade_action a
            SET latest_logo_id = (SELECT i.logo_id FROM facade_implementation i
                                   WHERE i.action_id = a.id AND i.logo_id IS NOT NULL
                                   ORDER BY i.updated_at DESC, i.id DESC LIMIT 1)
          WHERE a.latest_logo_id = ANY($1)",
        "DELETE FROM facade_blokargport WHERE blok_id = ANY($1)",
        "DELETE FROM facade_blok WHERE id = ANY($1)",
    ] {
        exec(conn, statement, &orphans).await?;
    }
    Ok(())
}

/// Of `candidates`, the bloks held by actions or implementations (`held_by_action`) that none
/// holds any more (`ActionBlok.blok`, `ImplementationInteraction.blok`) and no task shows: deleted, with
/// their dependencies and arg ports. An action's own blok has neither; a declared ask or inform has
/// both, and is materialized for each task that shows it, so it stays while one shows it.
pub async fn gc_action_bloks(
    conn: &mut PgConnection,
    candidates: &[i64],
) -> Result<(), sqlx::Error> {
    if candidates.is_empty() {
        return Ok(());
    }
    let orphans = ids(
        conn,
        "SELECT b.id FROM facade_blok b
          WHERE b.id = ANY($1) AND b.held_by_action
            AND NOT EXISTS (SELECT 1 FROM facade_actionblok ab WHERE ab.blok_id = b.id)
            AND NOT EXISTS (SELECT 1 FROM facade_implementationinteraction ia WHERE ia.blok_id = b.id)
            AND NOT EXISTS (SELECT 1 FROM facade_materializedblok m WHERE m.blok_id = b.id)",
        candidates,
    )
    .await?;
    if orphans.is_empty() {
        return Ok(());
    }
    let dependencies = ids(
        conn,
        "SELECT id FROM facade_blokdependency WHERE blok_id = ANY($1)",
        &orphans,
    )
    .await?;
    delete_blok_dependencies(conn, &dependencies).await?;
    for statement in [
        "DELETE FROM facade_blokargport WHERE blok_id = ANY($1)",
        "DELETE FROM facade_blok WHERE id = ANY($1)",
    ] {
        exec(conn, statement, &orphans).await?;
    }
    Ok(())
}

/// An agent and everything below it. CASCADE: its tasks, implementations, states, sessions,
/// patches and snapshots, locks, shelve and drawers, schedules and triggers, signal
/// declarations, the bloks it declared with their mappings and placements, and its pins; the
/// provided templates no other agent holds go with them. SET_NULL: the tasks its schedules and triggers fired, and the shortcuts pinned to it. Refused like an implementation delete
/// while another agent's resolution still depends on one of its implementations (PROTECT).
pub async fn delete_agent(
    conn: &mut PgConnection,
    agent: i64,
) -> Result<Vec<DeletedImplementation>, DeleteError> {
    let agent = [agent];
    let tasks = ids(
        conn,
        "SELECT id FROM facade_task WHERE agent_id = ANY($1)",
        &agent,
    )
    .await?;
    delete_tasks(conn, &tasks).await?;
    let implementations = ids(
        conn,
        "SELECT id FROM facade_implementation WHERE agent_id = ANY($1)",
        &agent,
    )
    .await?;
    let deleted = delete_implementations(conn, &implementations).await?;
    let states = ids(
        conn,
        "SELECT id FROM facade_state WHERE agent_id = ANY($1)",
        &agent,
    )
    .await?;
    delete_states(conn, &states).await?;
    let held = ids(
        conn,
        "SELECT blok_id FROM facade_materializedblok WHERE declared_by_id = ANY($1)",
        &agent,
    )
    .await?;
    for statement in [
        "DELETE FROM facade_patch WHERE agent_id = ANY($1)
            OR session_id IN (SELECT id FROM facade_session WHERE agent_id = ANY($1))",
        "DELETE FROM facade_snapshot WHERE agent_id = ANY($1)
            OR session_id IN (SELECT id FROM facade_session WHERE agent_id = ANY($1))",
        "DELETE FROM facade_session WHERE agent_id = ANY($1)",
        "DELETE FROM facade_command WHERE agent_id = ANY($1)",
        "DELETE FROM facade_commandcursor WHERE agent_id = ANY($1)",
        "DELETE FROM facade_implementation_required_locks
          WHERE lock_id IN (SELECT id FROM facade_lock WHERE agent_id = ANY($1))",
        "DELETE FROM facade_lock WHERE agent_id = ANY($1)",
        "DELETE FROM facade_memorydrawer
          WHERE shelve_id IN (SELECT id FROM facade_memoryshelve WHERE agent_id = ANY($1))",
        "DELETE FROM facade_memoryshelve WHERE agent_id = ANY($1)",
        "UPDATE facade_task SET schedule_id = NULL
          WHERE schedule_id IN (SELECT id FROM facade_schedule WHERE agent_id = ANY($1))",
        "DELETE FROM facade_schedule WHERE agent_id = ANY($1)",
        "UPDATE facade_shortcut SET agent_id = NULL WHERE agent_id = ANY($1)",
        "UPDATE facade_task SET trigger_id = NULL
          WHERE trigger_id IN (SELECT id FROM facade_trigger WHERE agent_id = ANY($1))",
        "DELETE FROM facade_firing
          WHERE trigger_id IN (SELECT id FROM facade_trigger WHERE agent_id = ANY($1))",
        "DELETE FROM facade_trigger WHERE agent_id = ANY($1)",
        "DELETE FROM facade_placement WHERE agent_id = ANY($1)",
        "UPDATE facade_placement SET on_id = NULL WHERE on_id = ANY($1)",
        "DELETE FROM facade_taughtroute WHERE mover_id = ANY($1)
            OR from_slot_id IN (SELECT id FROM facade_slot WHERE agent_id = ANY($1))
            OR to_slot_id IN (SELECT id FROM facade_slot WHERE agent_id = ANY($1))",
        "UPDATE facade_placement SET slot_id = NULL
          WHERE slot_id IN (SELECT id FROM facade_slot WHERE agent_id = ANY($1))",
        "UPDATE facade_placement SET moving_to_id = NULL
          WHERE moving_to_id IN (SELECT id FROM facade_slot WHERE agent_id = ANY($1))",
        "DELETE FROM facade_occupancy
          WHERE slot_id IN (SELECT id FROM facade_slot WHERE agent_id = ANY($1))",
        "DELETE FROM facade_slot WHERE agent_id = ANY($1)",
        "UPDATE facade_booking SET resource_id = NULL
          WHERE resource_id IN (SELECT id FROM facade_resource WHERE agent_id = ANY($1))",
        "DELETE FROM facade_resourceblock
          WHERE resource_id IN (SELECT id FROM facade_resource WHERE agent_id = ANY($1))",
        "DELETE FROM facade_resource WHERE agent_id = ANY($1)",
        "DELETE FROM facade_thing WHERE agent_id = ANY($1)",
        "DELETE FROM facade_blokagentmapping WHERE agent_id = ANY($1)
            OR materialized_blok_id IN (SELECT id FROM facade_materializedblok WHERE declared_by_id = ANY($1))",
        "DELETE FROM facade_materializedblok WHERE declared_by_id = ANY($1)",
        "DELETE FROM facade_agent_pinned_by WHERE agent_id = ANY($1)",
        "DELETE FROM facade_agent WHERE id = ANY($1)",
    ] {
        exec(conn, statement, &agent).await?;
    }
    gc_provided_bloks(conn, &held).await?;
    Ok(deleted)
}
