"""Locks of things, slots and agents that tasks ask for (RFC-2, Part 6c). takt grants them."""

from django.db.models import Q

from facade import enums, models, takt, takt_api
from facade.caller_context import CallerContext
from facade.humans import _principal
from rekuest.contract import ADMIN, COORDINATOR
from rekuest_core.enums import Execution

MOVING = "moving"


def slot_key(name: str) -> str:
    return f"slot:{name}"


def may_break(context: CallerContext, lock: models.Lock) -> bool:
    """Whether takt (``locks::break_lock``) would let the person break it."""
    if lock.hold_by is None or lock.request_id is None:
        return False
    if {COORDINATOR, ADMIN} & set(context.roles):
        return True
    run = (lock.hold_by.root or lock.hold_by).caller
    return run is not None and run.user_id == context.user.pk


def is_unconfirmed(lock: models.Lock) -> bool:
    """Whether only a person can still say that nothing moves: every task of the holder's is
    over, and one of them its agent never reported ended (takt's ``still_running``)."""
    if lock.hold_by is None or not lock.hold_by.is_done:
        return False
    unconfirmed, level = False, [lock.hold_by]
    while level:
        if any(not task.is_done and task.dispatch_attempts for task in level):
            return False
        unconfirmed = unconfirmed or any(task.end_unconfirmed for task in level)
        level = list(models.Task.objects.filter(parent__in=level))
    return unconfirmed


def break_lock(context: CallerContext, lock: str, confirmed: bool) -> models.Task:
    answer = takt.call(
        takt_api.BREAK_LOCK,
        takt_api.BreakLockRequest(
            principal=_principal(context), lock=lock, confirmed=confirmed
        ),
    )
    return models.Task.objects.get(pk=answer.task)


def refuse_while_moved(agent: models.Agent, slot: models.Slot | None = None) -> None:
    """Nobody says where a thing is while a task moves it, what stands on it, or fills the slot.
    A workflow that only keeps it for a while moves nothing itself."""
    things, frontier = {agent.pk}, {agent.pk}
    while frontier:
        frontier = (
            set(
                models.Placement.objects.filter(
                    on_id__in=frontier, agent__kind=enums.AgentKind.THING.value
                ).values_list("agent_id", flat=True)
            )
            - things
        )
        things |= frontier
    wanted = Q(agent_id__in=things, key=MOVING, agent__kind=enums.AgentKind.THING.value)
    if slot is not None:
        wanted |= Q(agent_id=slot.agent_id, key=slot_key(slot.name))
    held = (
        models.Lock.objects.filter(wanted, hold_by__isnull=False)
        .exclude(
            key=MOVING,
            hold_by__implementation__execution=Execution.WORKFLOW.value,
        )
        .select_related("agent", "hold_by__action")
        .first()
    )
    if held is None or held.hold_by is None:
        return
    what = (
        f"{held.agent.name} is being moved"
        if held.key == MOVING
        else f"{held.agent.name}.{held.key.removeprefix('slot:')} is kept"
    )
    raise ValueError(
        f"{what} by {held.hold_by.action.name} (task {held.hold_by.pk}): stop that first."
    )
