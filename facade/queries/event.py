from typing import cast

import strawberry
from kante.types import Info

from facade import models, types
from facade.types.base import scoped_get


def event(
    info: Info,
    id: strawberry.ID,
) -> types.TaskEvent:
    return cast(
        "types.TaskEvent",
        scoped_get(models.TaskEvent, info, id, field="task__agent__organization"),
    )
