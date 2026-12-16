import datetime
import json
from typing import cast

import strawberry
from django.db.models import BooleanField, Exists, OuterRef, Q
from django.db.models.expressions import RawSQL
from kante.types import Info

from facade import enums, models, types
from facade.models.booking import overlapping
from facade.types.base import build_prescoped_queryset

AGENT_IDENTIFIER = "@rekuest/agent"


def involves(agent: str) -> Q:
    """A task involves an agent when it runs on it, books it (as ``@rekuest/agent:<id>``, or a
    booking profile of it; the task or any task under it), takes it as an arg (``acted_on``),
    or got it for one of its dependencies (the top level of ``Task.dependencies``)."""
    booked = models.Booking.objects.filter(
        Q(task=OuterRef("pk")) | Q(task__root=OuterRef("pk"))
    ).filter(Q(identifier=AGENT_IDENTIFIER, object=agent) | Q(resource__agent_id=agent))
    depends = RawSQL(
        "jsonb_path_exists(COALESCE(facade_task.dependencies, '{}'::jsonb), "
        "'$.*[*] ? (@.agent == $id)', %s::jsonb)",
        (json.dumps({"id": agent}),),
        output_field=BooleanField(),
    )
    return (
        Q(agent_id=agent)
        | Exists(booked)
        | Q(acted_on__overlap=[f"{AGENT_IDENTIFIER}:{agent}"])
        | Q(depends)
    )


def calendar(
    info: Info,
    start: datetime.datetime,
    end: datetime.datetime,
    agents: list[strawberry.ID] | None = None,
    agent_kinds: list[enums.AgentKind] | None = None,
    identifier: str | None = None,
    object: strawberry.ID | None = None,
    involving: list[strawberry.ID] | None = None,
) -> list[types.Task]:
    """The planned work that takes any of ``[start, end)``, earliest first: root tasks scheduled
    for a time or booking something. Runs started at once, booking nothing, are left out.
    With ``involving``, only tasks that involve every one of those agents (``involves``)."""
    if end <= start:
        raise ValueError("end must be after start")
    if end - start > datetime.timedelta(days=62):
        raise ValueError("A calendar shows at most 62 days at once")
    tasks = build_prescoped_queryset(
        info,
        models.Task.objects.filter(parent__isnull=True),
        field="agent__organization",
    ).filter(
        Q(not_before__isnull=False)
        | Exists(models.Booking.objects.filter(task=OuterRef("pk")))
    )
    if agents:
        tasks = tasks.filter(agent_id__in=[str(a) for a in agents])
    if agent_kinds:
        tasks = tasks.filter(agent__kind__in=[kind.value for kind in agent_kinds])
    if identifier is not None or object is not None:
        booked = models.Booking.objects.filter(task=OuterRef("pk"))
        if identifier is not None:
            booked = booked.filter(identifier=identifier)
        if object is not None:
            booked = booked.filter(object=str(object))
        tasks = tasks.filter(Exists(booked))
    for agent in involving or []:
        tasks = tasks.filter(involves(str(agent)))
    return cast(
        "list[types.Task]",
        list(
            overlapping(tasks, start, end, task="").order_by("span_start", "id")[:2000]
        ),
    )
