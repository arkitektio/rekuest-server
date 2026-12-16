"""Bookings: when a thing is taken by a task (RFC-1, part 2).

A booking is scheduling, not enforcement: nothing stops a run on a booked thing. Its times are its
task's (``Booking.span``), so moving or ending the task moves or ends its bookings.
"""

import datetime
from typing import TypeVar

from django.db import models
from django.db.models import (
    DateTimeField,
    DurationField,
    ExpressionWrapper,
    F,
    QuerySet,
    Value,
)
from django.db.models.functions import Coalesce, Greatest, Now

M = TypeVar("M", bound=models.Model)

#: A booking whose task has no duration lasts this long.
DEFAULT_DURATION = datetime.timedelta(hours=1)


class Booking(models.Model):
    """A task occupies a thing (``@mikro/setup:1``) for as long as it runs or is planned to."""

    task_id: int
    organization_id: int
    resource_id: int | None

    task = models.ForeignKey(
        "Task",
        on_delete=models.CASCADE,
        related_name="bookings",
        help_text="The task that occupies the thing",
    )
    organization = models.ForeignKey(
        "authentikate.Organization",
        on_delete=models.CASCADE,
        related_name="bookings",
        help_text="The organization the thing is booked in",
    )
    identifier = models.CharField(
        max_length=1000, help_text="The thing's structure identifier, e.g. @mikro/setup"
    )
    object = models.CharField(
        max_length=1000, help_text="The thing's id within its structure"
    )
    resource = models.ForeignKey(
        "Resource",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="bookings",
        help_text="The resource booked, when one is it (by id, or linking identifier and object)",
    )
    answer = models.CharField(
        max_length=20,
        null=True,
        blank=True,
        choices=[
            ("REQUESTED", "Requested"),
            ("ACCEPTED", "Accepted"),
            ("DECLINED", "Declined"),
        ],
        help_text="A person's answer to being booked; null for things. Advisory, never a gate",
    )
    answer_reason = models.TextField(null=True, blank=True)
    answered_at = models.DateTimeField(null=True, blank=True)
    must_confirm = models.BooleanField(
        default=False,
        db_default=False,
        help_text="Hold the task at its time unless this person accepted",
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())

    class Meta:
        constraints = [
            models.UniqueConstraint(
                fields=["task", "identifier", "object"], name="booking_unique_per_task"
            )
        ]
        indexes = [
            models.Index(
                fields=["organization", "identifier", "object"],
                name="booking_thing_idx",
            )
        ]

    def __str__(self) -> str:
        return f"{self.identifier}:{self.object} for task {self.task_id}"


def with_span(queryset: QuerySet[M], task: str = "task__") -> QuerySet[M]:
    """``queryset`` with ``span_start`` and ``span_end``: the times of its task (reached by the
    ``task`` lookup prefix, ``""`` for tasks), as takt reads them (``bookings::SPAN_START`` /
    ``SPAN_END``)."""
    start = Coalesce(
        F(f"{task}not_before"), F(f"{task}dispatched_at"), F(f"{task}created_at")
    )
    length = ExpressionWrapper(
        Coalesce(
            F(f"{task}duration_seconds"), Value(int(DEFAULT_DURATION.total_seconds()))
        )
        * Value(datetime.timedelta(seconds=1)),
        output_field=DurationField(),
    )
    end = Coalesce(
        F(f"{task}finished_at"),
        Greatest(
            Now(), ExpressionWrapper(start + length, output_field=DateTimeField())
        ),
        output_field=DateTimeField(),
    )
    return queryset.annotate(span_start=start, span_end=end)


def overlapping(
    queryset: QuerySet[M],
    start: datetime.datetime,
    end: datetime.datetime,
    task: str = "task__",
) -> QuerySet[M]:
    """The rows of ``queryset`` whose task takes any of ``[start, end)``."""
    # A task cancelled before it was due ended before it started: it took no time.
    return (
        with_span(queryset, task)
        .filter(span_start__lt=end, span_end__gt=start)
        .filter(span_end__gt=F("span_start"))
    )
