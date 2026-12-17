"""Booking profiles and things (RFC-2)."""

import builtins
import datetime
from typing import TYPE_CHECKING, Annotated, cast

import strawberry
import strawberry_django
from django.db.models import QuerySet
from kante.types import Info

from facade import filters, models
from facade.models.booking import overlapping
from facade.types.base import build_prescoped_queryset, row_of

if TYPE_CHECKING:
    from facade.types.agent import Agent
    from facade.types.auth import User
    from facade.types.booking import Booking


@strawberry.type(description="One opening of a resource's week, on its own clock.")
class Opening:
    weekday: int = strawberry.field(description="0 (Monday) to 6 (Sunday)")
    opens: str = strawberry.field(description="HH:MM")
    closes: str = strawberry.field(description="HH:MM; 24:00 for midnight")


@strawberry_django.type(
    models.ResourceBlock,
    description="A span a resource cannot be booked: closed (repairs, holidays), or its person busy.",
)
class ResourceBlock:
    id: strawberry.ID
    start: datetime.datetime
    end: datetime.datetime
    reason: str | None
    source: str | None = strawberry_django.field(
        description="Null: made here. Else the busy feed it came from."
    )
    resource: Annotated["Resource", strawberry.lazy("facade.types.resource")]
    creator: Annotated["User", strawberry.lazy("facade.types.auth")] | None
    created_at: datetime.datetime


@strawberry_django.type(
    models.Resource,
    filters=filters.ResourceFilter,
    ordering=filters.ResourceOrder,
    pagination=True,
    description="The booking profile of an agent (a vibratome, a holder, a robot, a person): how many tasks it holds at once and when it can be booked. Booking is scheduling, not enforcement.",
)
class Resource:
    id: strawberry.ID
    agent: Annotated["Agent", strawberry.lazy("facade.types.agent")] = (
        strawberry_django.field(
            description="The agent it makes bookable; its own planned and started work occupies it too"
        )
    )
    capacity: int = strawberry_django.field(
        description="How many tasks may hold it at once"
    )
    link_identifier: str | None = strawberry_django.field(
        description="What it is in its own service (@mikro/setup)"
    )
    link_object: str | None = strawberry_django.field(description="That object's id")
    timezone: str = strawberry_django.field(
        description="The wall clock its hours are on"
    )
    creator: Annotated["User", strawberry.lazy("facade.types.auth")] | None
    created_at: datetime.datetime

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.Resource], info: Info, **kwargs: builtins.object
    ) -> QuerySet[models.Resource]:
        return build_prescoped_queryset(info, queryset, field="organization")

    @strawberry_django.field(description="When it can be booked; null: any time.")
    def weekly(self) -> list[Opening] | None:
        week = cast("models.Resource", self).weekly
        if week is None:
            return None
        return [
            Opening(weekday=o["weekday"], opens=o["opens"], closes=o["closes"])
            for o in week
        ]

    @strawberry_django.field(description="When it is closed, overlapping [start, end).")
    def blocks(
        self, start: datetime.datetime, end: datetime.datetime
    ) -> list[ResourceBlock]:
        resource = cast("models.Resource", self)
        return cast(
            "list[ResourceBlock]",
            list(
                models.ResourceBlock.objects.filter(
                    resource=resource, start__lt=end, end__gt=start
                ).order_by("start")
            ),
        )

    @strawberry_django.field(
        description="Its bookings overlapping [start, end), earliest first."
    )
    def bookings(
        self, start: datetime.datetime, end: datetime.datetime
    ) -> list[Annotated["Booking", strawberry.lazy("facade.types.booking")]]:
        resource = cast("models.Resource", self)
        return cast(
            "list[Booking]",
            list(
                overlapping(
                    models.Booking.objects.filter(resource=resource).select_related(
                        "task"
                    ),
                    start,
                    end,
                ).order_by("span_start", "id")
            ),
        )


@strawberry.type(description="How to get one: print it, or order it.")
class ThingSource:
    print: str | None = strawberry.field(
        description="An asset to print it from (an STL)"
    )
    vendor: str | None = None
    part: str | None = strawberry.field(
        default=None, description="The vendor's part number"
    )


@strawberry_django.type(
    models.Thing,
    description="What makes an agent a thing: its label and design. An action that carries only one label of thing takes no other.",
)
class Thing:
    id: strawberry.ID
    label: str | None = strawberry_django.field(
        description="Free text that filters lists and pickers ('holder')"
    )
    description: str | None
    model: str | None = strawberry_django.field(
        description="How it looks: an asset (a GLB)"
    )
    made_from: str | None = strawberry_django.field(
        description="The hash of the design it was made from, if any"
    )

    @strawberry_django.field(
        description="[x, y, z] in meters: the box it takes. Null: fit unchecked",
        deprecation_reason="Read its agent's extent.",
    )
    def footprint(self) -> list[float] | None:
        return row_of(self, models.Thing).agent.extent

    dynamic_slots: bool = strawberry_django.field(
        description="Things are put down anywhere on it (a bench top): each makes a slot where it lands"
    )
    creator: Annotated["User", strawberry.lazy("facade.types.auth")] | None
    created_at: datetime.datetime

    @strawberry_django.field(description="How to get one.")
    def source(self) -> ThingSource | None:
        source = cast("models.Thing", self).source
        if not isinstance(source, dict):
            return None
        return ThingSource(
            print=source.get("print"),
            vendor=source.get("vendor"),
            part=source.get("part"),
        )
