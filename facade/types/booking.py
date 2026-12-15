import builtins
import datetime
from typing import TYPE_CHECKING, Annotated, cast

import strawberry
import strawberry_django
from django.db.models import QuerySet
from kante.types import Info

from facade import models
from facade.models.booking import overlapping, with_span
from facade.types.base import build_prescoped_queryset

if TYPE_CHECKING:
    from facade.types.task import Task


def _span(booking: models.Booking) -> tuple[datetime.datetime, datetime.datetime]:
    """Its times: annotated by the query, else read off one row."""
    start = getattr(booking, "span_start", None)
    end = getattr(booking, "span_end", None)
    if start is None or end is None:
        row = with_span(models.Booking.objects.filter(pk=booking.pk)).get()
        start, end = row.span_start, row.span_end  # pyright: ignore[reportAttributeAccessIssue]  annotations
    return start, end


@strawberry_django.type(
    models.Booking,
    description="A thing (e.g. a setup) a task occupies for its time: scheduling, not enforcement. Its times are its task's.",
)
class Booking:
    id: strawberry.ID
    identifier: str = strawberry.field(
        description="The thing's structure identifier, e.g. @mikro/setup"
    )
    object: str = strawberry.field(description="The thing's id within its structure")
    task: Annotated["Task", strawberry.lazy("facade.types.task")] = strawberry.field(
        description="The task that occupies it."
    )

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.Booking], info: Info, **kwargs: builtins.object
    ) -> QuerySet[models.Booking]:
        return build_prescoped_queryset(info, queryset, field="organization")

    @strawberry_django.field(
        description="When it starts: its task's notBefore, else its dispatch, else its creation."
    )
    def start(self) -> datetime.datetime:
        return _span(cast("models.Booking", self))[0]

    @strawberry_django.field(
        description="When it ends: its task's end, else the later of now and start + duration (an hour when none)."
    )
    def end(self) -> datetime.datetime:
        return _span(cast("models.Booking", self))[1]

    @strawberry_django.field(
        description="Other bookings of the same thing that overlap this one."
    )
    def clashes(self, info: Info) -> list["Booking"]:
        booking = cast("models.Booking", self)
        start, end = _span(booking)
        others = models.Booking.objects.filter(
            organization_id=booking.organization_id,
            identifier=booking.identifier,
            object=booking.object,
        ).exclude(pk=booking.pk)
        return cast("list[Booking]", list(overlapping(others, start, end)))
