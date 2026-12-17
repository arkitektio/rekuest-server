# pyright: reportExplicitAny=false
# strawberry-django's `auto` (a field whose type comes from the model) is itself spelled `Any`.
"""Filters and orders for tasks, task events and task instructs."""

from __future__ import annotations

import datetime

import strawberry
import strawberry_django
from arkitekt_service.collaborations.filters import SharingFilterMixin
from django.db.models import Exists, OuterRef, Q, QuerySet
from strawberry import auto
from strawberry.types import Info
from strawberry_django.fields.filter_order import filter_field

from facade import enums, models


def human_for_me_q(info: Info, prefix: str = "") -> Q:
    """Open tasks on the requester's own human agent."""
    request = info.context.request
    return Q(
        **{
            f"{prefix}is_done": False,
            f"{prefix}agent__kind": enums.AgentKind.HUMAN.value,
            f"{prefix}agent__client__client_id": "rekuest:human",
            f"{prefix}agent__user": request.user,
            f"{prefix}agent__organization": request.organization,
        }
    )


def held_for_me_q(info: Info, prefix: str = "") -> Q:
    """Open holds the requester decides: those of runs they started (``decide``'s rule)."""
    request = info.context.request
    held = Q(
        **{
            f"{prefix}is_done": False,
            f"{prefix}latest_event_kind": enums.TaskEventKind.HELD.value,
            f"{prefix}caller__organization": request.organization,
        }
    )
    started_by_me = Q(
        **{f"{prefix}root__isnull": True, f"{prefix}caller__user": request.user}
    ) | Q(**{f"{prefix}root__caller__user": request.user})
    # A parent or root waiting on a held child carries its HELD too (with `held`): only the
    # held task itself is listed.
    later = models.TaskEvent.objects.filter(
        task=OuterRef("task"),
        kind=enums.TaskEventKind.HELD.value,
        id__gt=OuterRef("id"),
    )
    watching = models.TaskEvent.objects.filter(
        ~Exists(later),
        task=OuterRef(f"{prefix}pk"),
        kind=enums.TaskEventKind.HELD.value,
        value__has_key="held",
    )
    return held & started_by_me & Q(~Exists(watching))


@strawberry_django.order_type(models.Task)
class TaskOrder:
    created_at: auto
    finished_at: auto


@strawberry_django.filter_type(models.Task, description="A way to filter tasks")
class TaskFilter(SharingFilterMixin):
    @filter_field(description="Filter by IDs of the tasks")
    def ids(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: list[strawberry.ID],
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}id__in": value}), Q()

    @filter_field(
        description="Filter by the client ID of the app the executing agent is registered to"
    )
    def client_id(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}agent__client__client_id": value}), Q()

    @filter_field(
        description="Open tasks in your inbox: on your own human agent (true), or not (false)"
    )
    def human_for_me(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: bool,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        mine = human_for_me_q(info, prefix)
        return queryset, mine if value else ~mine

    @filter_field(
        description="Open holds you are the one to decide (true): held tasks of runs you started"
    )
    def held_for_me(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: bool,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        mine = held_for_me_q(info, prefix)
        return queryset, mine if value else ~mine

    @filter_field(description="Filter by the latest lifecycle event of the task")
    def state(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: list[enums.TaskEventKind],
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}latest_event_kind__in": value}), Q()

    @filter_field(
        description="Filter by the implementation the task is currently mapped to"
    )
    def implementation(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}implementation_id": value}), Q()

    @filter_field(description="Filter by the action the task was assigned to")
    def action(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}action_id": value}), Q()

    @filter_field(description="Filter by the agent executing the task")
    def agent(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}agent_id": value}), Q()

    @filter_field(
        description="Only tasks on agents of these kinds: HUMAN for what people were asked to do"
    )
    def agent_kind(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: list[enums.AgentKind],
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        kinds = [k.value for k in value]
        return queryset.filter(**{f"{prefix}agent__kind__in": kinds}), Q()

    @filter_field(
        description="Filter by the caller that created the task: the ID of a Caller row (one client, user and organization), not a user. For a person use `user`."
    )
    def caller(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}caller_id": value}), Q()

    @filter_field(
        description="Filter by the user (their sub) on whose behalf the task was created, whatever client they used."
    )
    def user(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}caller__user__sub": value}), Q()

    @filter_field(description="Filter by the direct parent task")
    def parent(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}parent_id": value}), Q()

    @filter_field(description="Filter by the root task of the execution tree")
    def root(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}root_id": value}), Q()

    @filter_field(
        description="Keep only root tasks (true) or only descendants of a root (false)"
    )
    def root_isnull(
        self, info: Info, queryset: QuerySet[models.Task], value: bool, prefix: str
    ) -> tuple[QuerySet[models.Task], Q]:
        # ``root``, not ``parent``: a deeper descendant has a non-null ``root`` but its ``parent``
        # points at an intermediate task, so ``parent__isnull`` would not identify roots. This
        # matches ``queries.my_tasks`` and the ``tasks`` subscription.
        return queryset.filter(**{f"{prefix}root__isnull": value}), Q()

    @filter_field(
        description="Keep only workflows someone started (true): root tasks no schedule ran and no trigger or signal fired: what a person would share (`shareWorkflow` takes any root task). False keeps every other task"
    )
    def human_induced(
        self, info: Info, queryset: QuerySet[models.Task], value: bool, prefix: str
    ) -> tuple[QuerySet[models.Task], Q]:
        # ``trigger_depth`` too: a fired task keeps it when its trigger is deleted (SET_NULL).
        started = Q(
            **{
                f"{prefix}root__isnull": True,
                f"{prefix}schedule__isnull": True,
                f"{prefix}trigger__isnull": True,
                f"{prefix}signal__isnull": True,
                f"{prefix}trigger_depth": 0,
            }
        )
        return queryset, started if value else ~started

    @filter_field(description="Filter by whether the task has finished")
    def is_done(
        self, info: Info, queryset: QuerySet[models.Task], value: bool, prefix: str
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}is_done": value}), Q()

    @filter_field(description="Filter by the structures this task acted on")
    def acted_on(
        self, info: Info, queryset: QuerySet[models.Task], value: list[str], prefix: str
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}acted_on__overlap": value}), Q()

    @filter_field(
        description="The moves of a thing, by its agent: its own tasks, and the tasks that carried it"
    )
    def moves_of(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset, Q(**{f"{prefix}agent": value}) | Q(
            **{f"{prefix}acted_on__overlap": [f"@rekuest/thing:{value}"]}
        )

    @filter_field(
        description="Filter by the canonical args hash (the replay-discovery key)"
    )
    def args_hash(
        self, info: Info, queryset: QuerySet[models.Task], value: str, prefix: str
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}args_hash": value}), Q()

    @filter_field(description="Filter by the caller-supplied reference of the task")
    def reference(
        self, info: Info, queryset: QuerySet[models.Task], value: str, prefix: str
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}reference": value}), Q()

    @filter_field(description="Keep the runs of this schedule")
    def schedule(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}schedule_id": value}), Q()

    @filter_field(description="Keep the runs this trigger fired")
    def trigger(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}trigger_id": value}), Q()

    @filter_field(description="Keep the runs this signal caused")
    def signal(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}signal_id": value}), Q()

    @filter_field(description="Only tasks created before this timestamp")
    def created_before(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: datetime.datetime,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}created_at__lt": value}), Q()

    @filter_field(description="Only tasks created after this timestamp")
    def created_after(
        self,
        info: Info,
        queryset: QuerySet[models.Task],
        value: datetime.datetime,
        prefix: str,
    ) -> tuple[QuerySet[models.Task], Q]:
        return queryset.filter(**{f"{prefix}created_at__gt": value}), Q()


@strawberry_django.order_type(models.TaskEvent)
class TaskEventOrder:
    created_at: auto
    agent_pos: auto
    step: auto


@strawberry_django.filter_type(
    models.TaskEvent, description="A way to filter task events"
)
class TaskEventFilter:
    @filter_field(description="Filter by IDs of the task events")
    def ids(
        self,
        info: Info,
        queryset: QuerySet[models.TaskEvent],
        value: list[strawberry.ID],
        prefix: str,
    ) -> tuple[QuerySet[models.TaskEvent], Q]:
        return queryset.filter(**{f"{prefix}id__in": value}), Q()

    @filter_field(description="Filter by the kind of the event")
    def kind(
        self,
        info: Info,
        queryset: QuerySet[models.TaskEvent],
        value: list[enums.TaskEventKind],
        prefix: str,
    ) -> tuple[QuerySet[models.TaskEvent], Q]:
        return queryset.filter(**{f"{prefix}kind__in": value}), Q()


@strawberry_django.filter_type(
    models.TaskInstruct, description="A way to filter task instructs"
)
class TaskInstructFilter:
    """``TaskInstruct.kind`` is populated from ``TaskInstructChoices``, not ``TaskEventChoices`` —
    filtering it through ``TaskEventFilter`` matched nothing and returned silently empty results."""

    @filter_field(description="Filter by IDs of the task instructs")
    def ids(
        self,
        info: Info,
        queryset: QuerySet[models.TaskInstruct],
        value: list[strawberry.ID],
        prefix: str,
    ) -> tuple[QuerySet[models.TaskInstruct], Q]:
        return queryset.filter(**{f"{prefix}id__in": value}), Q()

    @filter_field(description="Filter by the kind of the instruction")
    def kind(
        self,
        info: Info,
        queryset: QuerySet[models.TaskInstruct],
        value: list[enums.TaskInstructKind],
        prefix: str,
    ) -> tuple[QuerySet[models.TaskInstruct], Q]:
        return queryset.filter(**{f"{prefix}kind__in": value}), Q()
