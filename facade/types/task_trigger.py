import datetime
from typing import TYPE_CHECKING, Annotated

import strawberry
import strawberry_django
from django.db.models import QuerySet
from kante.types import Info

from facade import enums, models
from facade.types.base import build_prescoped_queryset
from rekuest_core import scalars as rscalars

if TYPE_CHECKING:
    from facade.types.task import Task


@strawberry_django.type(
    models.TaskTrigger,
    description="What a signal does to one task: hold, reassign, cancel, interrupt or pause it. It changes only its own task, and lives as long as it.",
)
class TaskTrigger:
    id: strawberry.ID
    task: Annotated["Task", strawberry.lazy("facade.types.task")]
    kind: enums.SignalKind
    identifier: str
    about: str = strawberry.field(
        description="What the signal must be about: `resource` or an argument key."
    )
    conditions: rscalars.AnyDefault
    reaction: enums.TaskTriggerReaction
    created_at: datetime.datetime
    last_fired_at: datetime.datetime | None

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.TaskTrigger], info: Info, **kwargs: object
    ) -> QuerySet[models.TaskTrigger]:
        return build_prescoped_queryset(
            info, queryset, field="task__agent__organization"
        )
