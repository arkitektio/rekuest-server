import datetime
from typing import cast

import strawberry
from django.db.models import Exists, OuterRef, Q
from kante.types import Info

from facade import enums, models, types
from facade.models.booking import overlapping
from facade.types.base import build_prescoped_queryset


def calendar(
    info: Info,
    start: datetime.datetime,
    end: datetime.datetime,
    agents: list[strawberry.ID] | None = None,
    agent_kinds: list[enums.AgentKind] | None = None,
    identifier: str | None = None,
    object: strawberry.ID | None = None,
) -> list[types.Task]:
    """The planned work that takes any of ``[start, end)``, earliest first: root tasks scheduled
    for a time or booking something. Runs started at once, booking nothing, are left out."""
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
    return cast(
        "list[types.Task]",
        list(
            overlapping(tasks, start, end, task="").order_by("span_start", "id")[:2000]
        ),
    )
