import uuid
from collections.abc import Iterable

from authentikate.models import App, Organization
from django.contrib.auth import get_user_model
from django.contrib.postgres.fields import ArrayField
from django.contrib.postgres.indexes import GinIndex
from django.db import models
from django.db.models.base import ModelBase
from django.db.models.functions import Now
from django_choices_field import TextChoicesField

from facade import enums


class Task(models.Model):
    """A constant log of a tasks transition through finding a Action, Implementation and finally Pod , also a store for its results"""

    # Declared for the type checker: Django adds these (a foreign key's id column, a
    # reverse relation's manager) without saying so in a way it can read.
    action_id: int
    agent_id: int
    caller_id: int | None
    implementation_id: int | None
    parent_id: int | None
    root_id: int | None
    schedule_id: int | None
    signal_id: int | None
    trigger_id: int | None
    space_id: int | None
    deadman_session_id: str | None

    acted_on = ArrayField(
        base_field=models.CharField(max_length=1000),
        help_text="Which structures were acted on in this task",
        default=list,
        db_default=[],
    )
    implementation = models.ForeignKey(
        "Implementation",
        on_delete=models.SET_NULL,
        help_text="Which implementation is the task currently mapped (can be reassigned)?",
        related_name="tasks",
        blank=True,
        null=True,
        # ``task_impl_created_idx`` leads with this column and answers every lookup by it.
        db_index=False,
    )
    resolution = models.ForeignKey(
        "Resolution",
        on_delete=models.CASCADE,
        help_text="The resolution used for this task",
        related_name="tasks",
        blank=True,
        null=True,
    )
    action = models.ForeignKey(
        "Action",
        on_delete=models.CASCADE,
        help_text="The action this was assigned to",
        related_name="tasks",
    )
    ephemeral = models.BooleanField(
        default=False,
        help_text="Dropped a while after it ends (the ephemeral retention) and never offered for replay: a call made with ``ephemeral``, a schedule's ``ephemeral_runs``, and what those call.",
        db_default=False,
    )
    reference = models.CharField(
        max_length=1000,
        default=uuid.uuid4,
        help_text="The Unique identifier of this Task considering its parent",
    )
    on_lost = models.CharField(
        max_length=20,
        null=True,
        blank=True,
        help_text="What its assign asked for should the agent be lost while it runs: FAIL (ends LOST), RESUME (a workflow goes on from what it recorded) or RESTART (an idempotent action is run again from the start). NULL is the implementation's default: a workflow resumes, anything else ends LOST.",
    )
    max_resumes = models.PositiveIntegerField(
        null=True,
        blank=True,
        help_text="How often its assign lets it be sent again (resumed or restarted) after its agent was lost, before it ends LOST after all. NULL is the server's own limit.",
    )
    parent_step = models.PositiveBigIntegerField(
        null=True,
        blank=True,
        help_text="The parent's step this child took (the AssignRequest's parent_step). A task's history is its events and patches by step, plus its children by parent_step. NULL for roots and for children of agents without numbering.",
    )
    resumes = models.PositiveIntegerField(
        default=0,
        help_text="How often this workflow was sent again after its agent died. Capped: an agent that dies every time does not resume it forever.",
        db_default=0,
    )
    code_hash = models.CharField(
        max_length=128,
        null=True,
        blank=True,
        help_text="The implementation's code hash when the task was dispatched. A workflow is only resumed while its implementation still has this hash.",
    )
    call_key = models.CharField(
        max_length=1000,
        null=True,
        blank=True,
        help_text="What the parent calls this child: its own key, or one derived from the action, args and occurrence. A call re-issued with the same key finds this child, even at another step (concurrent calls reserve steps in no fixed order).",
    )
    dependency = models.CharField(
        max_length=1000,
        null=True,
        blank=True,
        help_text="The reference of the dependency this task was assigned to (e.g. imagej)",
        default="general",
        db_default="general",
    )
    dependency_method = models.CharField(
        max_length=1000,
        null=True,
        blank=True,
        help_text="The action of the dependency this task was assigned to (e.g. imagej.fft )",
    )
    capture = models.BooleanField(
        default=False,
        help_text="Should we capture the logs and events of this Task (e.g. for debugging or auditing purposes)?",
        db_default=False,
    )
    is_higher_order_child = models.BooleanField(
        default=False,
        help_text="Whether this task is the lower child of a higher-order wrapper — its yields/terminals unfold onto the wrapper. Lets the event hot path skip the parent lookup for ordinary tasks.",
        db_default=False,
    )
    parent = models.ForeignKey(
        "self",
        on_delete=models.CASCADE,
        null=True,
        blank=True,
        help_text="The Tasks parent (the one that created this (none if there is no parent))",
        related_name="children",
    )
    root = models.ForeignKey(
        "self",
        on_delete=models.CASCADE,
        null=True,
        blank=True,
        help_text="The Root parent (the one that was created by the user (none if this is the root))",
        related_name="all_children",
    )
    args = models.JSONField(
        blank=True, null=True, help_text="The Args", default=dict, db_default={}
    )
    args_hash = models.CharField(
        max_length=64,
        null=True,
        blank=True,
        db_index=True,
        help_text="Canonical sha256 of the assign args (provenance canonicalization v1) — the replay-discovery key",
    )
    dependencies = models.JSONField(
        blank=True, null=True, help_text="The Args", default=dict, db_default={}
    )
    taken_over = models.JSONField(
        null=True,
        blank=True,
        help_text="Dependencies a person does by hand for the rest of the run: {key: {agent, user, at}}. `dependencies` keeps what was planned",
    )
    caller = models.ForeignKey(
        "Caller",
        on_delete=models.CASCADE,
        help_text="The caller (client/user/organization) that created this Task",
        null=True,
        blank=True,
        related_name="tasks",
    )
    agent = models.ForeignKey(
        "Agent",
        on_delete=models.CASCADE,
        max_length=1000,
        help_text="This Task app",
        related_name="tasks",
    )
    latest_event_kind = TextChoicesField(
        max_length=1000,
        choices_enum=enums.TaskEventChoices,  # pyright: ignore[reportCallIssue]  django-choices-field's stub predates db_default
        help_text="The latest Status of this Provision (transitioned by events)",
    )
    latest_instruct_kind = TextChoicesField(
        max_length=1000,
        choices_enum=enums.TaskInstructChoices,  # pyright: ignore[reportCallIssue]  django-choices-field's stub predates db_default
        help_text="The latest Instruct of this Provision (transitioned by events)",
    )
    policy = models.CharField(
        max_length=20,
        choices=enums.TaskPolicyChoices.choices,
        default="ASK",
        db_default="ASK",
        help_text="ASK: a child an agent assigns waits until a person approves it (HELD), and the task's own holds wait for a decision. AUTO: both are approved without asking. A root's is set on its assign; a child always takes its parent's.",
    )
    space = models.ForeignKey(
        "Space",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="tasks",
        help_text="The space the caller started this run in (the assign's `space` hint): where a client draws the action's overlay over the placed agents. Only a UI reads it; nothing runs differently.",
    )
    state_requires = models.JSONField(
        null=True,
        blank=True,
        help_text="What the agent's state must hold for the task to run ([{state, path, operator, value}]), sent with every dispatch of it. The agent tests it with the task's locks held; on a mismatch the task ends FAILED with code STATE_PRECONDITION.",
    )
    traceparent = models.CharField(
        max_length=64,
        null=True,
        blank=True,
        help_text="Where in a trace the task was assigned (W3C Trace Context), sent with every dispatch of it: what its agent does for it belongs to that trace. Written by takt; null where nobody traces.",
    )
    is_done = models.BooleanField(
        default=False,
        help_text="Is this Task done (e.g. has it been completed and resulted in an error?)",
        db_default=False,
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())
    finished_at = models.DateTimeField(null=True, blank=True)
    updated_at = models.DateTimeField(auto_now=True, db_default=Now())
    # --- What a live task shows, kept by takt as each event is recorded ------------------
    # Written in the same statement as the event (takt's ``insert_event``), never by Django,
    # and without bumping ``revision``: they summarise the events, they are not a new state.
    # A client following a task reads these instead of carrying its whole event history.
    latest_progress = models.IntegerField(
        null=True,
        blank=True,
        help_text="The progress (0-100) of the latest PROGRESS event that carried one.",
    )
    latest_message = models.CharField(
        max_length=30000,
        null=True,
        blank=True,
        help_text="The message of the latest event that carried one.",
    )
    latest_returns = models.JSONField(
        null=True,
        blank=True,
        help_text="The returns of the latest YIELD event.",
    )
    revision = models.PositiveBigIntegerField(
        default=1,
        db_default=1,
        help_text="Monotonic per-task version, bumped by every write to this row (see ``save``). Carried in the task change feeds so a consumer can discard an update that arrives out of order — with several backends writing, channel-layer arrival order is not commit order.",
    )
    event_seq = models.PositiveBigIntegerField(
        default=0,
        db_default=0,
        help_text="The task_seq of its newest event. Taken (and incremented) by takt's ``insert_event`` under this row's lock, so a task's events are numbered 1, 2, 3 … in commit order: the cursor a caller session replays from.",
    )
    # --- The dead man switch (takt's caller sessions) ------------------------------------
    deadman_seconds = models.PositiveIntegerField(
        null=True,
        blank=True,
        help_text="Cancel this task when ``deadman_session`` has been gone for longer than this. NULL = never: a task does not depend on the window that started it unless it asked to.",
    )
    deadman_session = models.ForeignKey(
        "CallerSession",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="deadman_tasks",
        help_text="The caller session whose absence cancels this task (with ``deadman_seconds``).",
    )
    # --- Deadline bookkeeping -------------------------------------------------------------
    # Every deadline the server enforces lives in these columns rather than in a process-local
    # timer, so any takt replica (or a freshly restarted one) can act on it — see takt's ``reaper.rs``.
    step = models.BooleanField(
        default=False,
        db_default=False,
        help_text="Whether this task was assigned in step mode — persisted so a redelivered Assign stays stepped.",
    )
    dispatched_at = models.DateTimeField(
        null=True,
        blank=True,
        help_text="When the Assign was last handed to the agent's transport. NULL = never pushed (virtual higher-order wrapper, or the push failed) — the pickup watchdog owns the retry.",
    )
    dispatch_attempts = models.PositiveSmallIntegerField(
        default=0,
        db_default=0,
        help_text="How many times the Assign was dispatched (the pickup watchdog redelivers once, then fails the task).",
    )
    schedule = models.ForeignKey(
        "Schedule",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="tasks",
        help_text="The schedule this task is a run of, if any",
    )
    signal = models.ForeignKey(
        "Signal",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="tasks",
        help_text="The signal that caused this task, if a trigger fired it",
    )
    trigger = models.ForeignKey(
        "Trigger",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="tasks",
        help_text="The trigger that fired this task, if any",
    )
    trigger_depth = models.PositiveSmallIntegerField(
        default=0,
        db_default=0,
        help_text="How many trigger firings lead to this task (its causing task's depth + 1); bounds trigger loops",
    )
    not_before = models.DateTimeField(
        null=True,
        blank=True,
        help_text="Hold the Assign back until then. NULL = dispatch on creation. A delayed task stays undispatched (``dispatch_attempts == 0``) until the reaper's ``dispatch_due_tasks`` hands it over; its pickup deadline starts at that dispatch, not at creation.",
    )
    duration_seconds = models.PositiveIntegerField(
        null=True,
        blank=True,
        help_text="How long the task is expected to take, in seconds: what its bookings and the calendar assume. Set on assign or reschedule, else the implementation's estimate. NULL: not worked out (an immediate task without bookings).",
    )
    duration_explicit = models.BooleanField(
        default=False,
        db_default=False,
        help_text="Whether `duration_seconds` was given by a person; otherwise it is the estimate, worked out again on reassign.",
    )
    remind_before_seconds = models.PositiveIntegerField(
        null=True,
        blank=True,
        help_text="A scheduled task reminds this long before `not_before` (an UPCOMING log event). NULL: the server's default (15 minutes); 0: never.",
    )
    reminded_at = models.DateTimeField(
        null=True,
        blank=True,
        help_text="When it reminded; cleared by reschedule and reassign, so it reminds again.",
    )
    picked_up_at = models.DateTimeField(
        null=True,
        blank=True,
        help_text="When the executing agent first reported ANYTHING about this task. ``latest_event_kind`` cannot answer this: Progress/Log/Yield never move it, so a healthy running task still reads QUEUED.",
    )
    interrupt_at = models.DateTimeField(
        null=True,
        blank=True,
        help_text="Deadline after which an unconfirmed cancel is escalated to an interrupt (auto_interrupt / control deadline).",
    )
    end_unconfirmed = models.BooleanField(
        default=False,
        db_default=False,
        help_text="The server ended it by itself and its agent has not said it stopped: the locks over it stay.",
    )
    waiting_for = models.JSONField(
        null=True,
        blank=True,
        help_text="What it waits for while it runs: {locks: [{agent, key, held_by}], why?, circle?: [task]}",
    )

    def __str__(self) -> str:
        return f"{self.latest_event_kind} for {self.action_id}"

    def save(
        self,
        *,
        force_insert: bool | tuple[ModelBase, ...] = False,
        force_update: bool = False,
        using: str | None = None,
        update_fields: Iterable[str] | None = None,
    ) -> None:
        """Every update bumps ``revision`` — atomically, in the database.

        ``F("revision") + 1`` rather than ``self.revision + 1``: the latter is only right when the
        instance was read under a row lock, and not every writer holds one. Django assigns the
        value the UPDATE returned back onto the instance *before* ``post_save`` fires, so the
        change-feed payload built there carries the fresh integer. ``updated_at`` rides along:
        ``auto_now`` is silently skipped whenever ``update_fields`` omits it, which is how nearly
        every task write is made — it used to be frozen at creation time.

        ``.update()`` sites bypass this on purpose: they touch only bookkeeping columns
        (``dispatched_at``, ``picked_up_at``, ``interrupt_at``) that no
        change feed carries.
        """
        fields = None if update_fields is None else list(update_fields)
        if not self._state.adding and (fields is None or len(fields) > 0):
            self.revision = models.F("revision") + 1
            if fields is not None:
                fields = list({*fields, "revision", "updated_at"})
        super().save(
            force_insert=force_insert,
            force_update=force_update,
            using=using,
            update_fields=fields,
        )

    class Meta:
        constraints = [
            # THE assign idempotency guarantee. ``assign`` dedupes on the caller-supplied
            # reference with a read-then-create; with more than one backend two retries of the
            # same assign land on different processes at the same instant, both read "absent",
            # and without this both create a task and both dispatch it — the work runs twice.
            # NULL callers are distinct in Postgres, so caller-less rows are unaffected. The
            # constraint's own index serves the dedupe lookup.
            models.UniqueConstraint(
                fields=["caller", "reference"], name="task_unique_reference_per_caller"
            ),
            # One child per step of a parent: a call re-issued after a restart (same parent, same
            # step, fresh reference) must find the child it already created, not run it again.
            # NULL parent_step (everything but numbered child calls) stays distinct.
            models.UniqueConstraint(
                fields=["parent", "parent_step"], name="task_unique_step_per_parent"
            ),
            # One child per key of a parent: the same, for concurrent calls, whose steps differ
            # from one run to the next. NULL call_key (roots, keyless agents) stays distinct.
            models.UniqueConstraint(
                fields=["parent", "call_key"], name="task_unique_call_key_per_parent"
            ),
        ]
        indexes = [
            # The org-scoped ``tasks`` list. The org restriction lives on Agent (see
            # ``types.Task.get_queryset`` -> ``agent__organization``), so this is the Task-side
            # half of that join; it doubles as the ``agent`` filter and supplies the default
            # ``-created_at`` ordering and the created_before/after range without a sort node.
            models.Index(
                fields=["agent", "-created_at"], name="task_agent_created_idx"
            ),
            # "The task this implementation last ran as" (the ``latestTask`` feed's snapshot) and
            # the ``implementation`` filter with its default ordering: one probe, no sort node.
            # It stands in for the foreign key's own index, so the table carries no extra one.
            models.Index(
                fields=["implementation", "-created_at"], name="task_impl_created_idx"
            ),
            # ``TaskFilter.state`` (latest_event_kind__in) org-wide, with the same ordering.
            # Leading with a ~16-value column is fine because the second column is the sort key.
            models.Index(
                fields=["latest_event_kind", "-created_at"],
                name="task_state_created_idx",
            ),
            # ``TaskFilter.acted_on`` uses ``acted_on__overlap`` (``&&``) on an ArrayField. A btree
            # cannot answer overlap at all, so GIN is the only index type that avoids a seq scan.
            GinIndex(fields=["acted_on"], name="task_acted_on_gin_idx"),
            # ``queries.my_tasks``: filter(caller=, root__isnull=True, is_done=False)
            # .order_by("-created_at"). Both booleans are constants of that query, so they belong
            # in the condition — the partial index only ever holds the small live-root set.
            models.Index(
                fields=["caller", "-created_at"],
                condition=models.Q(root__isnull=True, is_done=False),
                name="task_my_root_open_idx",
            ),
            # ``queries.reusable_task_for``: args_hash is the selective key, the action ids come
            # from the Action-side hash/pure/organization predicate, ``-finished_at`` is the sort.
            models.Index(
                fields=["args_hash", "action", "-finished_at"],
                condition=models.Q(
                    is_done=True,
                    ephemeral=False,
                    latest_event_kind=enums.TaskEventChoices.COMPLETED,
                ),
                name="task_replay_idx",
            ),
            # The pickup watchdog: open tasks no agent has reported on yet, by dispatch time.
            models.Index(
                fields=["dispatched_at"],
                condition=models.Q(is_done=False, picked_up_at__isnull=True),
                name="task_unpicked_idx",
            ),
            # ``refill_schedules``: "does this schedule have an open run?" — at most one row each.
            models.Index(
                fields=["schedule"],
                condition=models.Q(is_done=False, schedule__isnull=False),
                name="task_schedule_open_idx",
            ),
            # ``dispatch_due_tasks``: delayed tasks that were never handed over, by due time.
            models.Index(
                fields=["not_before"],
                condition=models.Q(
                    is_done=False, dispatch_attempts=0, not_before__isnull=False
                ),
                name="task_not_before_due_idx",
            ),
            # ``remind_upcoming_tasks``: scheduled tasks that have not reminded yet.
            models.Index(
                fields=["not_before"],
                condition=models.Q(
                    is_done=False,
                    dispatch_attempts=0,
                    not_before__isnull=False,
                    reminded_at__isnull=True,
                ),
                name="task_remind_due_idx",
            ),
            # The cancel→interrupt escalation sweep: only rows with a pending deadline.
            models.Index(
                fields=["interrupt_at"],
                condition=models.Q(is_done=False, interrupt_at__isnull=False),
                name="task_interrupt_due_idx",
            ),
            # The agent-disconnect and orphaned-executor sweeps (``ModelPersistBackend``,
            # takt's ``reaper.rs``) all run filter(agent_id=, is_done=False). A partial index holds
            # only in-flight rows instead of walking that agent's whole history.
            models.Index(
                fields=["agent"],
                condition=models.Q(is_done=False),
                name="task_agent_open_idx",
            ),
            # The retention sweep: filter(is_done=True, root__isnull=True, finished_at__lt=cutoff).
            # Partial on exactly those constants so it only ever holds terminal roots.
            models.Index(
                fields=["finished_at"],
                condition=models.Q(is_done=True, root__isnull=True),
                name="task_retention_idx",
            ),
            # The same for ephemeral tasks, called ones too.
            models.Index(
                fields=["finished_at"],
                condition=models.Q(ephemeral=True, is_done=True),
                name="task_ephemeral_idx",
            ),
        ]


class TaskEvent(models.Model):
    # Declared for the type checker: Django adds these (a foreign key's id column, a
    # reverse relation's manager) without saying so in a way it can read.
    task_id: int
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())
    task = models.ForeignKey(
        Task,
        help_text="The task this log item belongs to",
        related_name="events",
        on_delete=models.CASCADE,
    )
    delegated_to = models.ForeignKey(
        Task,
        help_text="If this event was delegated to another task, which one?",
        related_name="delegated_events",
        on_delete=models.CASCADE,
        null=True,
        blank=True,
    )
    returns = models.JSONField(
        help_text="The returns of the events (true for yield events)",
        null=True,
        blank=True,
    )
    progress = models.IntegerField(
        help_text="The progress of the task (0-100) (set for yield events)",
        null=True,
        blank=True,
    )
    message = models.CharField(max_length=30000, null=True, blank=True)
    # Status Field
    kind = TextChoicesField(
        max_length=1000,
        choices_enum=enums.TaskEventChoices,  # pyright: ignore[reportCallIssue]  django-choices-field's stub predates db_default
        help_text="The event kind",
    )
    level = TextChoicesField(
        max_length=1000,
        choices_enum=enums.LogLevelChoices,  # pyright: ignore[reportCallIssue]  django-choices-field's stub predates db_default
        help_text="The log level (LOG events)",
        null=True,
        blank=True,
    )
    agent_pos = models.PositiveBigIntegerField(
        null=True,
        blank=True,
        help_text="The session position (pos) of the report that wrote this event. NULL for server-written events and for agents without numbering.",
    )
    agent_session = models.CharField(
        max_length=1000,
        null=True,
        blank=True,
        help_text="The journal session of the report that wrote this event: with agent_pos, the report's durable key. NULL for server-written events and for agents without numbering.",
    )
    agent_ts = models.DateTimeField(
        null=True,
        blank=True,
        help_text="When the agent recorded the report (the frame's agent_ts). NULL for server-written events and for agents without numbering.",
    )
    step = models.PositiveBigIntegerField(
        null=True,
        blank=True,
        help_text="The report's step within its task (the frame's task_step). A task's history is its events, patches and child tasks (parent_step) in step order. NULL for server-written events.",
    )
    effect = models.CharField(
        max_length=20,
        null=True,
        blank=True,
        help_text="EFFECT events: what the task took from outside itself (NOW, RANDOM, SLEEP, RECORD).",
    )
    key = models.CharField(
        max_length=1000,
        null=True,
        blank=True,
        help_text="EFFECT events: what the task calls this value (its own key, or the effect kind and occurrence). A replay matches values by key.",
    )
    value = models.JSONField(
        null=True,
        blank=True,
        help_text="EFFECT events: the value taken (NOW: epoch seconds, RANDOM: hex, SLEEP: the deadline in epoch seconds), which a replay returns instead of taking a new one.",
    )
    task_seq = models.PositiveBigIntegerField(
        null=True,
        blank=True,
        help_text="The event's number within its task (1, 2, 3 …), in commit order: unlike the id, 'every event after task_seq n' misses none. Set by takt's ``insert_event``; NULL only for rows written outside it (tests).",
    )

    class Meta:
        constraints = [
            # One value per key: a resumed run replays the first, and a late resend of the
            # same effect (from the dead process's journal) must not add a second.
            models.UniqueConstraint(
                fields=["task", "key"],
                condition=models.Q(kind="EFFECT", key__isnull=False),
                name="task_event_one_effect_per_key",
            ),
            # One event per report: a report sent again (its projection was written, its
            # position never confirmed) must not be stored a second time.
            models.UniqueConstraint(
                fields=["task", "agent_session", "agent_pos"],
                condition=models.Q(
                    agent_session__isnull=False, agent_pos__isnull=False
                ),
                name="task_event_one_per_report",
            ),
            # One event per number: also the index a replay "after task_seq n" reads.
            models.UniqueConstraint(
                fields=["task", "task_seq"],
                condition=models.Q(task_seq__isnull=False),
                name="task_event_one_per_seq",
            ),
        ]
        indexes = [
            # Events written without a number (by a takt older than task_seq, during a rolling
            # deploy): what takt's reaper numbers, found without reading the whole table.
            models.Index(
                fields=["task"],
                condition=models.Q(task_seq__isnull=True),
                name="task_event_unnumbered",
            ),
        ]


class TaskInstruct(models.Model):
    caller = models.ForeignKey(
        "Caller",
        on_delete=models.CASCADE,
        null=True,
        blank=True,
        help_text="Which caller created this Instruction (if any?)",
        related_name="task_instructs",
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())
    task = models.ForeignKey(
        Task,
        help_text="The task this log item belongs to",
        related_name="instructs",
        on_delete=models.CASCADE,
    )
    # Status Field
    kind = TextChoicesField(
        max_length=1000,
        choices_enum=enums.TaskInstructChoices,  # pyright: ignore[reportCallIssue]  django-choices-field's stub predates db_default
        help_text="The event kind",
    )


class ActionAllowance(models.Model):
    """A user's rule that an action runs without asking them: their auto list.

    Under an ``ASK`` run a child an agent assigns is held until the user approves it. An
    allowance lets it through unasked. It names the action by ``app`` and ``key``, so a new
    version of the action is still allowed. ``asker_app`` / ``asker_key`` name the action that
    asks (the parent task's); both null is whoever asks. ``run`` set, it holds only under that
    root task and goes with it; null, it holds for every run that is for the user.

    Only the user writes one, with a decision or by hand: never the agent that asks.
    """

    user = models.ForeignKey(
        get_user_model(),
        on_delete=models.CASCADE,
        related_name="action_allowances",
        help_text="The user whose runs it is for",
    )
    organization = models.ForeignKey(
        Organization,
        on_delete=models.CASCADE,
        related_name="action_allowances",
        help_text="The organization it holds in",
    )
    app = models.ForeignKey(
        App,
        on_delete=models.CASCADE,
        related_name="action_allowances",
        help_text="The app of the action that runs without asking",
    )
    key = models.CharField(
        max_length=2000,
        help_text="The key of the action that runs without asking, in its app (every version)",
    )
    asker_app = models.ForeignKey(
        App,
        on_delete=models.CASCADE,
        null=True,
        blank=True,
        related_name="asker_allowances",
        help_text="The app of the action that may ask for it; null for whoever asks",
    )
    asker_key = models.CharField(
        max_length=2000,
        null=True,
        blank=True,
        help_text="The key of the action that may ask for it; null for whoever asks",
    )
    # Deleted with its run in the database too (0013): takt deletes tasks with its own SQL.
    run = models.ForeignKey(
        Task,
        on_delete=models.CASCADE,
        null=True,
        blank=True,
        related_name="allowances",
        help_text="The root task it holds under; null for every run of the user",
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())

    class Meta:
        constraints = [
            # One rule of each shape: null ("whoever asks", "every run") counts as a value here.
            models.UniqueConstraint(
                fields=[
                    "user",
                    "organization",
                    "app",
                    "key",
                    "asker_app",
                    "asker_key",
                    "run",
                ],
                name="one_allowance_per_rule",
                nulls_distinct=False,
            ),
        ]

    def __str__(self) -> str:
        return f"{self.user_id} allows {self.app_id}:{self.key}"
