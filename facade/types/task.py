"""Task types, their statistics resolver, events and instructs."""

from __future__ import annotations

import datetime
from typing import TYPE_CHECKING, cast

import strawberry
import strawberry_django
from arkitekt_service.collaborations.guests import guest_of
from django.db.models import QuerySet
from kante.types import Info

from facade import enums, filters, humans, models, scalars
from facade.caller_context import CallerContext
from facade.models.booking import with_span
from facade.takt_api import DependencyLevel
from facade.types.base import build_prescoped_queryset, row_of
from facade.types.booking import Booking
from facade.types.dependency import ResolvedAgentDependency, resolved_level
from facade.types.task_trigger import TaskTrigger
from rekuest_core import scalars as rscalars

if TYPE_CHECKING:
    # Named in annotations only: strawberry resolves them when it builds the schema.
    from facade.types.action import Action
    from facade.types.agent import Agent, Lock
    from facade.types.auth import App, Caller
    from facade.types.blok import ActionBlok, MaterializedBlok
    from facade.types.dependency import Resolution
    from facade.types.implementation import Implementation
    from facade.types.schedule import Schedule
    from facade.types.threed import Space
    from facade.types.trigger import Signal, Trigger


@strawberry.type(
    description="A blok a task showed a person: to ask (the task holds until they answer through it) or to inform."
)
class TaskBlok:
    materialized_blok: MaterializedBlok = strawberry.field(
        description="What it shows: a materialization of scope TASK, opened on its args."
    )
    role: enums.TaskBlokRole = strawberry.field(description="ASK or INFORM.")
    status: enums.TaskBlokStatus = strawberry.field(
        description="Where it stands: an ask WAITING, ANSWERED, DISMISSED or GONE (the task ended first); an inform SHOWN."
    )
    message: str | None = strawberry.field(description="What the task said with it.")
    values: scalars.Args | None = strawberry.field(
        description="The answer to an ask, by the blok's returns."
    )
    decided_by: str | None = strawberry.field(
        description="The user (sub) who answered or dismissed an ask."
    )
    created_at: datetime.datetime = strawberry.field(
        description="When the task showed it."
    )
    live: bool = strawberry.field(
        description="Whether the task keeps changing it: follow takt's `blok:<materializedBlok>` session topic while it has not `ended`."
    )
    ended: enums.TaskBlokEnd | None = strawberry.field(
        description="How a live inform ended: as its task said, else as the task itself did. Null while it is live, and for a blok that never was."
    )


@strawberry.type(
    description="An agent a task got for one of its action's dependencies, as it was resolved when the task was assigned."
)
class TaskDependencyAgent:
    key: str = strawberry.field(
        description="The dependency key, as the action's implementation declares it and the action's bloks name it."
    )
    agent: Agent = strawberry.field(
        description="The agent bound to it for this run. A key bound to several agents comes once per agent."
    )


@strawberry.type(description="A lock a task waits for (RFC-2, Part 6c).")
class AwaitedLock:
    key: str = strawberry.field(
        description="`moving` (a thing), `slot:<name>`, or an agent's own lock."
    )
    agent: Agent
    held_by: Task | None = strawberry.field(
        description="Who has it; null where its agent uses it itself and does not say for what."
    )


def awaited_locks(task: models.Task) -> list[AwaitedLock]:
    waits = (task.waiting_for or {}).get("locks", [])
    agents = models.Agent.objects.in_bulk([int(w["agent"]) for w in waits])
    tasks = models.Task.objects.in_bulk(
        [int(w["held_by"]) for w in waits if w.get("held_by")]
    )
    return [
        AwaitedLock(
            key=w["key"],
            agent=cast("Agent", agents[int(w["agent"])]),
            held_by=cast("Task | None", tasks.get(int(w.get("held_by") or 0))),
        )
        for w in waits
        if int(w["agent"]) in agents
    ]


def dependency_agents(task: models.Task) -> list[TaskDependencyAgent]:
    """The top level of the dependency tree frozen on ``task`` (``Task.dependencies``): per key, the agents it got, in order."""
    level = DependencyLevel.model_validate({"dependencies": task.dependencies or {}})
    return _agents_of(
        task,
        [
            (key, agent.agent)
            for key, agents in level.dependencies.items()
            for agent in agents or []
        ],
    )


def _agents_of(
    task: models.Task, bound: list[tuple[str, str]]
) -> list[TaskDependencyAgent]:
    agents = models.Agent.objects.filter(
        id__in=[agent for _, agent in bound if agent.isdigit()],
        organization_id__in=models.Agent.objects.filter(pk=task.agent_id).values(
            "organization_id"
        ),
    ).in_bulk()
    return [
        TaskDependencyAgent(key=key, agent=cast("Agent", agents[int(agent)]))
        for key, agent in bound
        if agent.isdigit() and int(agent) in agents
    ]


_STOPPED_KINDS = ("CANCELLED", "INTERRUPTED")


def _live_end(
    task: models.Task, said: list[dict[str, object]]
) -> enums.TaskBlokEnd | None:
    """How the live inform ``said`` is about ended: by its newest event, else with its task."""
    ended = said[-1].get("ended") if said else None
    if ended is not None:
        return enums.TaskBlokEnd(str(ended))
    if not task.is_done:
        return None
    if task.latest_event_kind == "COMPLETED":
        return enums.TaskBlokEnd.DONE
    if task.latest_event_kind in _STOPPED_KINDS:
        return enums.TaskBlokEnd.STOPPED
    return enums.TaskBlokEnd.FAILED


def task_bloks(task: models.Task, info: Info | None = None) -> list[TaskBlok]:
    """The bloks ``task`` showed, oldest first, each with where it stands (read off its events).

    An ask's ``HELD`` event names its materialization; the ``DECIDED`` that follows it is its
    answer. An inform's ``INFORM`` event names it; a live one has another when it ends.

    For a guest (``info`` of their request), only the materializations in their collaborations:
    those of the bloks the task made from its BSX come with a shared task, those of a blok an
    implementation declares (shared by every task of it) do not.
    """
    shown = list(task.shown_bloks.all().order_by("id"))
    guest = guest_of(info) if info is not None else None
    if guest is not None:
        shown = [materialized for materialized in shown if guest.sees(materialized)]
    if not shown:
        return []
    events = list(
        task.events.filter(kind__in=["HELD", "DECIDED", "INFORM"])
        .order_by("id")
        .values("kind", "value", "message", "created_at")
    )
    bloks = []
    for materialized in shown:
        key = str(materialized.id)
        named = next(
            (
                i
                for i, e in enumerate(events)
                if e["kind"] in ("HELD", "INFORM")
                and (e["value"] or {}).get("blok") == key
            ),
            None,
        )
        event = events[named] if named is not None else None
        role = enums.TaskBlokRole(materialized.task_role or "INFORM")
        values, decided_by = None, None
        said = [
            e["value"]
            for e in events
            if e["kind"] == "INFORM" and (e["value"] or {}).get("blok") == key
        ]
        live = any(value.get("live") for value in said)
        if role == enums.TaskBlokRole.INFORM:
            status = enums.TaskBlokStatus.SHOWN
        else:
            decision = (
                next(
                    (e for e in events[(named or 0) + 1 :] if e["kind"] == "DECIDED"),
                    None,
                )
                if named is not None
                else None
            )
            if decision is not None:
                answer = decision["value"] or {}
                status = (
                    enums.TaskBlokStatus.ANSWERED
                    if answer.get("approved")
                    else enums.TaskBlokStatus.DISMISSED
                )
                values, decided_by = answer.get("values"), answer.get("user")
            elif task.is_done:
                status = enums.TaskBlokStatus.GONE
            else:
                status = enums.TaskBlokStatus.WAITING
        bloks.append(
            TaskBlok(
                materialized_blok=cast("MaterializedBlok", materialized),
                role=role,
                status=status,
                message=event["message"] if event else None,
                values=cast("scalars.Args | None", values),
                decided_by=decided_by,
                created_at=event["created_at"] if event else materialized.created_at,
                live=live,
                ended=_live_end(task, said) if live else None,
            )
        )
    return bloks


def _occupied(task: models.Task) -> tuple[datetime.datetime, datetime.datetime]:
    """Its calendar span: annotated by the query (``calendar``), else read off one row."""
    start = getattr(task, "span_start", None)
    end = getattr(task, "span_end", None)
    if start is None or end is None:
        row = with_span(models.Task.objects.filter(pk=task.pk), "").get()
        start, end = row.span_start, row.span_end  # pyright: ignore[reportAttributeAccessIssue]  annotations
    return start, end


def _rooms(task: models.Task) -> QuerySet[models.Space]:
    """The spaces where the task's agent, bound dependencies and booked agents are placed."""
    agents = {task.agent_id} if task.agent_id else set()
    for bound in (task.dependencies or {}).values():
        for each in bound if isinstance(bound, list) else []:
            if isinstance(each, dict) and str(each.get("agent", "")).isdigit():
                agents.add(int(each["agent"]))
    agents |= set(
        models.Booking.objects.filter(task=task, resource__isnull=False).values_list(
            "resource__agent_id", flat=True
        )
    )
    return models.Space.objects.filter(placements__agent_id__in=agents).distinct()


@strawberry_django.type(
    models.Task,
    filters=filters.TaskFilter,
    ordering=filters.TaskOrder,
    pagination=True,
    description="Tracks the assignment of an implementation to a specific task.",
)
class Task:
    id: strawberry.ID = strawberry_django.field(description="Unique ID of the task.")
    reference: str | None = strawberry_django.field(
        description="Optional external reference for tracking."
    )
    is_done: bool = strawberry_django.field(
        description="Indicates if the task is completed."
    )
    args: rscalars.AnyDefault = strawberry_django.field(
        description="Arguments used in the task."
    )
    held_locks: list[Lock] = strawberry_django.field(
        description="The locks this task holds right now."
    )
    args_hash: str | None = strawberry_django.field(
        description="Canonical sha256 of the assign args — the replay-discovery key."
    )
    dependencies: rscalars.AnyDefault = strawberry_django.field(
        description="The used dependencies for this assignemnet"
    )
    resolution: Resolution | None = strawberry.field(
        description="Resolution used to resolve dependencies for this task."
    )
    root: Task | None = strawberry.field(description="Root task in the creation chain.")
    parent: Task | None = strawberry.field(
        description="Parent task that triggered this one."
    )
    parent_step: int | None = strawberry_django.field(
        description="The parent's step this child took; null for roots and for children of agents without numbering."
    )
    call_key: str | None = strawberry_django.field(
        description="What the parent calls this child; null for roots and for keyless agents."
    )
    action: Action = strawberry.field(description="Action assigned.")
    capture: bool = strawberry.field(
        description="Indicates if the task is being captured for logging or debugging."
    )
    implementation: Implementation | None = strawberry.field(
        description="Implementation assigned to execute. Null until the task is mapped to one."
    )
    latest_event_kind: enums.TaskEventKind = strawberry.field(
        description="Type of the latest event."
    )
    latest_instruct_kind: enums.TaskInstructKind = strawberry.field(
        description="Last instruction type."
    )
    policy: enums.TaskPolicy = strawberry.field(
        description="Whether the work agents ask for under this task waits for a person (ASK) or runs without asking (AUTO, auto-mode). A root's is set on its assign; a child takes its parent's."
    )
    caller: Caller | None = strawberry.field(
        description="Caller that created this task."
    )
    created_at: datetime.datetime = strawberry_django.field(
        description="Creation timestamp."
    )
    updated_at: datetime.datetime = strawberry_django.field(
        description="Last update timestamp."
    )
    revision: int = strawberry_django.field(
        description="Monotonic per-task version, bumped by every write. Pairs with the change feeds: discard a TaskChange whose revision is not greater than the one you hold."
    )
    finished_at: datetime.datetime | None = strawberry.field(
        description="Timestamp when the task was finished."
    )
    latest_progress: int | None = strawberry_django.field(
        description="Progress (0-100) of the latest PROGRESS event that carried one. Kept as events are recorded: follow a task with this, not with its events."
    )
    latest_message: str | None = strawberry_django.field(
        description="Message of the latest event that carried one."
    )
    latest_returns: rscalars.AnyDefault | None = strawberry_django.field(
        description="Returns of the latest YIELD event."
    )
    deadman_seconds: int | None = strawberry_django.field(
        description="The dead man switch: the task is cancelled when the window holding it has been gone this many seconds. Null: it never depends on a window."
    )

    @strawberry_django.field(
        description="Whether a window's session holds the task's dead man switch (it is armed)."
    )
    def deadman_armed(self) -> bool:
        task = row_of(self, models.Task)
        return task.deadman_seconds is not None and task.deadman_session_id is not None

    @strawberry_django.field(
        description="The bloks this task showed a person, oldest first: asks it holds on (or held on) and informs."
    )
    def bloks(self, info: Info) -> list[TaskBlok]:
        return task_bloks(row_of(self, models.Task), info)

    @strawberry_django.field(
        description="Its action's own bloks (`Action.bloks`), at most one per context: how a client shows this run, with each dependency key bound by `dependencyAgents`."
    )
    def action_bloks(self) -> list[ActionBlok]:
        return cast(
            "list[ActionBlok]",
            list(
                models.ActionBlok.objects.filter(
                    action_id=row_of(self, models.Task).action_id, phase="RUN"
                ).order_by("context")
            ),
        )

    @strawberry_django.field(
        description="The agents this run got for its action's dependencies, by key: the top level of the tree resolved when it was assigned. What an action blok's `<At dependency>` anchors at."
    )
    def dependency_agents(self) -> list[TaskDependencyAgent]:
        return dependency_agents(row_of(self, models.Task))

    @strawberry_django.field(
        description="The dependencies a person does by hand for the rest of this run (`takeOver`), each with their agent. `dependencyAgents` keeps who was planned."
    )
    def taken_over(self) -> list[TaskDependencyAgent]:
        task = row_of(self, models.Task)
        return _agents_of(
            task, [(k, by["agent"]) for k, by in (task.taken_over or {}).items()]
        )

    end_unconfirmed: bool = strawberry_django.field(
        description="The server ended it by itself and its agent has not said that its work stopped: locks over it stay."
    )

    @strawberry_django.field(
        description="The locks it waits for right now, while it runs."
    )
    def waiting_for(self) -> list[AwaitedLock]:
        return awaited_locks(row_of(self, models.Task))

    @strawberry_django.field(
        description="What is in its way, or in that of a task under it, and what to do about it ('Clear scope.stage: holder 2 is in it.'): it goes on by itself once that is seen to."
    )
    def waits_until(self) -> str | None:
        task = row_of(self, models.Task)
        return (task.waiting_for or {}).get("why") or (
            models.Task.objects.filter(
                root=task, is_done=False, waiting_for__has_key="why"
            )
            .order_by("pk")
            .values_list("waiting_for__why", flat=True)
            .first()
        )

    @strawberry_django.field(
        description="The tasks that wait for each other, this one among them: none can go on until one is stopped."
    )
    def waits_in_circle(self) -> list[Task]:
        circle = (row_of(self, models.Task).waiting_for or {}).get("circle", [])
        return cast("list[Task]", list(models.Task.objects.filter(pk__in=circle)))

    @strawberry_django.field(
        description="Whether this is a held move of your run you could do yourself (`takeOver`)."
    )
    def can_take_over(self, info: Info) -> bool:
        return humans.can_take_over(
            CallerContext.from_info(info), row_of(self, models.Task)
        )

    space: Space | None = strawberry_django.field(
        description="The space the caller started this run in (the assign's `space`): where a client draws the action's overlay. Null when none was named, or the space is gone."
    )
    schedule: Schedule | None = strawberry.field(
        description="The schedule this task is a run of, if any."
    )
    signal: Signal | None = strawberry.field(
        description="The signal that caused this task, if a trigger fired it."
    )
    trigger: Trigger | None = strawberry.field(
        description="The trigger that fired this task, if any."
    )
    not_before: datetime.datetime | None = strawberry.field(
        description="The task is held back until then (a delayed task); null = dispatched on creation."
    )
    duration_seconds: int | None = strawberry.field(
        description="How long the task is expected to take, in seconds: given on assign or reschedule, else the implementation's estimate. Null: not worked out."
    )
    duration_explicit: bool = strawberry.field(
        description="Whether a person gave the duration (otherwise it is the estimate)."
    )
    remind_before_seconds: int | None = strawberry.field(
        description="A scheduled task reminds this long before it starts. Null: the server's default (15 minutes); 0: never."
    )
    reminded_at: datetime.datetime | None = strawberry.field(
        description="When the scheduled task reminded that it is upcoming; null until then."
    )
    bookings: list[Booking] = strawberry.field(
        description="What the task occupies for its time (e.g. a setup)."
    )
    triggers: list[TaskTrigger] = strawberry.field(
        description="What signals do to this task."
    )
    acted_on: list[str] = strawberry.field(
        description="List of resources or entities this task acted upon."
    )
    children: list[Task] = strawberry.field(
        description="Child tasks spawned from this one."
    )
    agent: Agent | None = strawberry.field(
        description="Agent responsible for this task."
    )
    events: list[TaskEvent] = strawberry_django.field(description="The events")
    dependency: str | None = strawberry_django.field(
        description="The dependency thats linked to the parents execution if applicable."
    )
    dependency_method: str | None = strawberry_django.field(
        description="The method of the dependency that caused this task, if applicable."
    )

    @strawberry_django.field(description="List of recent instructions for this task.")
    def instructs(self) -> list[TaskInstruct]:
        return self.instructs.order_by("-created_at")[:10]

    @strawberry_django.field(
        description="When the task takes its time on a calendar: notBefore, else its dispatch, else its creation (its bookings' start)."
    )
    def occupies_from(self) -> datetime.datetime:
        return _occupied(row_of(self, models.Task))[0]

    @strawberry_django.field(
        description="Until when: its end, else the later of now and occupiesFrom + duration (an hour when none) (its bookings' end)."
    )
    def occupies_until(self) -> datetime.datetime:
        return _occupied(row_of(self, models.Task))[1]

    @strawberry_django.field(
        description="The rooms its agent, its bound dependencies and what it books are placed in."
    )
    def rooms(self) -> list[Space]:
        return cast("list[Space]", list(_rooms(row_of(self, models.Task))))

    @strawberry_django.field(
        description="Whether what it binds and books is placed in more than one room: flagged, never refused."
    )
    def split_across_rooms(self) -> bool:
        return _rooms(row_of(self, models.Task)).count() > 1

    @strawberry_django.field(
        description="A person's planned task past its time and not started: flagged, never failed; only a person ends it."
    )
    def overdue(self) -> bool:
        task = row_of(self, models.Task)
        return (
            not task.is_done
            and task.picked_up_at is None
            and task.not_before is not None
            and task.not_before < datetime.datetime.now(datetime.UTC)
            and task.agent is not None
            and task.agent.kind == enums.AgentKind.HUMAN.value
        )

    @strawberry_django.field(description="Get a specific argument by key.")
    def arg(self, key: str) -> scalars.Args | None:
        row = row_of(self, models.Task)
        return row.args.get(key, None)

    @strawberry_django.field(description="The resolved dependencies for this task.")
    def resolved_dependencies(self) -> list[ResolvedAgentDependency]:
        # The tree takt resolved when the task was assigned, as it stored it.
        row = row_of(self, models.Task)
        return resolved_level(
            DependencyLevel.model_validate({"dependencies": row.dependencies or {}}),
            row.implementation_id,
        )

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.Task], info: Info, **kwargs: object
    ) -> QuerySet[models.Task]:
        # Scope through the non-null ``agent`` FK, not ``implementation__action`` — the latter is
        # nullable, so its INNER JOIN silently dropped every not-yet-mapped (QUEUED/BOUND) task
        # and disagreed with the ``agent__organization`` scope ``TaskStats`` uses below.
        return build_prescoped_queryset(info, queryset, field="agent__organization")


@strawberry_django.type(
    models.TaskEvent,
    filters=filters.TaskEventFilter,
    ordering=filters.TaskEventOrder,
    pagination=True,
    description="An event that occurred during a task.",
)
class TaskEvent:
    id: strawberry.ID = strawberry_django.field(description="Unique ID of the event.")
    returns: rscalars.AnyDefault | None = strawberry_django.field(
        description="Optional return values."
    )
    task: Task = strawberry_django.field(description="Associated task.")
    kind: enums.TaskEventKind = strawberry_django.field(
        description="Kind of task event."
    )
    message: str | None = strawberry_django.field(
        description="Optional message associated with the event."
    )
    progress: int | None = strawberry_django.field(description="Progress percentage.")
    created_at: strawberry.auto = strawberry_django.field(
        description="Time when event was created."
    )
    delegated_to: Task | None = strawberry_django.field(
        description="If this event was delegated, the task it was delegated to."
    )
    agent_pos: int | None = strawberry_django.field(
        description="The session position (pos) of the report that wrote this event; null for server-written events and agents without numbering."
    )
    agent_ts: datetime.datetime | None = strawberry_django.field(
        description="When the agent recorded the report; null for server-written events and agents without numbering."
    )
    task_seq: int | None = strawberry_django.field(
        description="The event's number within its task (1, 2, 3 …) in commit order; the cursor to resume a task's events from."
    )
    step: int | None = strawberry_django.field(
        description="The report's step within its task; a task's history in step order. Null for server-written events."
    )
    effect: str | None = strawberry_django.field(
        description="EFFECT events: NOW, RANDOM, SLEEP or RECORD."
    )
    key: str | None = strawberry_django.field(
        description="EFFECT events: what the task calls this value; a replay matches values by key."
    )
    value: rscalars.AnyDefault | None = strawberry_django.field(
        description="EFFECT events: the value the task took (NOW: epoch seconds, RANDOM: hex, SLEEP: deadline). HELD: what waits for a decision ({kind: \"assign\", prompt, action, agent, args, caller_task, caller_agent} for a child an agent asked for, with held: the child's id on its parent and root; {kind: \"self\", prompt, details} for a task's own hold). DECIDED: the decision ({approved, answer, auto, user}). DENIED: {answer, user}. FAILED: {code} when the failure has one the protocol names (STATE_PRECONDITION: the agent's state did not match the task's stateRequires, and nothing of it ran). LOST: what is known about the lost run."
    )

    @strawberry_django.field(
        description="Log level of the event (LOG events; INFO when unset)."
    )
    def level(self) -> enums.LogLevel:
        return enums.LogLevel(str(self.level)) if self.level else enums.LogLevel.INFO

    @strawberry_django.field(description="Reference string for the event.")
    def reference(self) -> str | None:
        return self.task.reference


@strawberry_django.type(
    models.TaskInstruct,
    filters=filters.TaskInstructFilter,
    pagination=True,
    description="An instruct event for a specific task.",
)
class TaskInstruct:
    id: strawberry.ID = strawberry_django.field(
        description="Unique ID of the instruct event."
    )
    task: Task = strawberry_django.field(description="Task the instruction relates to.")
    kind: enums.TaskInstructKind = strawberry_django.field(
        description="Type of instruction."
    )
    created_at: strawberry.auto = strawberry_django.field(
        description="Time when instruction was issued."
    )


def _latest_action(
    info: Info, app_id: int | None, key: str | None
) -> models.Action | None:
    """The newest version of the action an allowance names by app and key, in the caller's organization."""
    if app_id is None or key is None:
        return None
    return (
        models.Action.objects.filter(
            organization=info.context.request.organization, app_id=app_id, key=key
        )
        .order_by("-id")
        .first()
    )


@strawberry_django.type(
    models.ActionAllowance,
    description="An entry of a user's auto list: an action that runs under their runs without asking them. It names the action by app and key, so every version of it; optionally the action that may ask for it; and optionally the one run it holds under.",
)
class ActionAllowance:
    id: strawberry.ID = strawberry_django.field(description="Allowance ID.")
    app: App = strawberry_django.field(
        description="The app of the action that runs without asking."
    )
    key: str = strawberry_django.field(
        description="The key of the action that runs without asking, in its app."
    )
    asker_app: App | None = strawberry_django.field(
        description="The app of the action that may ask for it; null for whoever asks."
    )
    asker_key: str | None = strawberry_django.field(
        description="The key of the action that may ask for it; null for whoever asks."
    )
    created_at: datetime.datetime = strawberry_django.field(
        description="When it was allowed."
    )

    @strawberry_django.field(
        description="The action that runs without asking: its newest version. Null once no version of it is registered."
    )
    def action(self, info: Info) -> Action | None:
        row = cast("models.ActionAllowance", self)
        return cast("Action | None", _latest_action(info, row.app_id, row.key))

    @strawberry_django.field(
        description="The action that may ask for it: its newest version. Null for whoever asks."
    )
    def asker(self, info: Info) -> Action | None:
        row = cast("models.ActionAllowance", self)
        return cast(
            "Action | None", _latest_action(info, row.asker_app_id, row.asker_key)
        )

    run: Task | None = strawberry_django.field(
        description="The root task it holds under; null for every run of the user."
    )


@strawberry.type(
    description="What is known of a task someone asked about: what its agent said of it, or, where the agent was not asked (it is away, or has not acknowledged the assign yet), what the server knows."
)
class TaskInquiry:
    task: strawberry.ID
    status: enums.TaskStatus | None = strawberry.field(
        description="What the agent said; ENDED for a task the server already closed. Null where the agent was not asked or did not answer: `detail` says why."
    )
    asked: bool = strawberry.field(description="Whether the agent was asked.")
    detail: str | None = strawberry.field(
        description="Why the agent was not asked, or why there is no answer."
    )
    step: int | None = strawberry.field(
        description="The last step the task reported, as the agent has it."
    )
    reported_at: datetime.datetime | None = strawberry.field(
        description="When the task last reported anything, as the agent has it."
    )
    progress: int | None = strawberry.field(
        description="What the task last said of its progress, as the agent has it."
    )
    message: str | None = strawberry.field(
        description="The message of its last progress or log, as the agent has it."
    )
