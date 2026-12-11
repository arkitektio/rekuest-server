"""Your own agent as a person, and how much waits on you."""

from typing import cast

from kante.types import Info

from facade import humans, models, types
from facade.caller_context import CallerContext
from facade.filters.task import held_for_me_q, human_for_me_q


def my_human_agent(info: Info) -> types.Agent | None:
    return cast(
        "types.Agent | None", humans.my_human_agent(CallerContext.from_info(info))
    )


def inbox_count(info: Info) -> int:
    return (
        models.Task.objects.filter(human_for_me_q(info) | held_for_me_q(info))
        .distinct()
        .count()
    )
