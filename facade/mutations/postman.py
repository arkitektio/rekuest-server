import datetime
import logging
from typing import cast

import strawberry
from kante.types import Info

from facade import enums, inputs, models, takt, task_triggers, types
from facade.caller_context import CallerContext

logger = logging.getLogger(__name__)


def _caller(info: Info) -> models.Caller:
    """The requesting identity, recorded on the TaskInstruct audit row of a control op."""
    return CallerContext.from_info(info).caller()


def assign(info: Info, input: inputs.AssignInput) -> types.Task:
    return cast(
        "types.Task", takt.assign(CallerContext.from_info(info), input.to_pydantic())
    )


def pause(info: Info, input: inputs.PauseInput) -> types.Task:
    return cast("types.Task", takt.pause(input.to_pydantic(), caller=_caller(info)))


def resume(info: Info, input: inputs.ResumeInput) -> types.Task:
    return cast("types.Task", takt.resume(input.to_pydantic(), caller=_caller(info)))


def decide(info: Info, input: inputs.DecideInput) -> types.Task:
    return cast(
        "types.Task", takt.decide(CallerContext.from_info(info), input.to_pydantic())
    )


def reschedule(info: Info, input: inputs.RescheduleInput) -> types.Task:
    return cast(
        "types.Task",
        takt.reschedule(CallerContext.from_info(info), input.to_pydantic()),
    )


def reassign(info: Info, input: inputs.ReassignInput) -> types.Task:
    return cast(
        "types.Task", takt.reassign(CallerContext.from_info(info), input.to_pydantic())
    )


def add_task_trigger(
    info: Info, input: inputs.AddTaskTriggerInput
) -> types.TaskTrigger:
    return cast(
        "types.TaskTrigger",
        task_triggers.add(CallerContext.from_info(info), input.to_pydantic()),
    )


def remove_task_trigger(info: Info, id: strawberry.ID) -> strawberry.ID:
    return strawberry.ID(task_triggers.remove(CallerContext.from_info(info), str(id)))


def inquire(info: Info, input: inputs.InquireInput) -> types.TaskInquiry:
    answer = takt.inquire(input.to_pydantic(), caller=_caller(info))
    return types.TaskInquiry(
        task=strawberry.ID(answer.task),
        status=enums.TaskStatus(answer.status) if answer.status else None,
        asked=answer.asked,
        detail=answer.detail,
        step=answer.step,
        reported_at=datetime.datetime.fromtimestamp(answer.reported_at, datetime.UTC)
        if answer.reported_at is not None
        else None,
        progress=answer.progress,
        message=answer.message,
    )


def cancel(info: Info, input: inputs.CancelInput) -> types.Task:
    return cast("types.Task", takt.cancel(input.to_pydantic(), caller=_caller(info)))


def interrupt(info: Info, input: inputs.InterruptInput) -> types.Task:
    return cast("types.Task", takt.interrupt(input.to_pydantic(), caller=_caller(info)))


def cancel_agent_tasks(info: Info, input: inputs.AgentTasksInput) -> list[types.Task]:
    return cast(
        "list[types.Task]",
        takt.cancel_agent_tasks(CallerContext.from_info(info), input.to_pydantic()),
    )


def interrupt_agent_tasks(
    info: Info, input: inputs.AgentTasksInput
) -> list[types.Task]:
    return cast(
        "list[types.Task]",
        takt.interrupt_agent_tasks(CallerContext.from_info(info), input.to_pydantic()),
    )


def collect(info: Info, input: inputs.CollectInput) -> list[str]:
    return takt.collect(CallerContext.from_info(info), input.to_pydantic())


def bounce(info: Info, input: inputs.BounceInput) -> types.Agent:
    return cast(
        "types.Agent", takt.bounce(CallerContext.from_info(info), input.to_pydantic())
    )


def kick(info: Info, input: inputs.KickInput) -> types.Agent:
    return cast(
        "types.Agent", takt.kick(CallerContext.from_info(info), input.to_pydantic())
    )


def block(info: Info, input: inputs.BlockInput) -> types.Agent:
    return cast(
        "types.Agent", takt.block(CallerContext.from_info(info), input.to_pydantic())
    )


def unblock(info: Info, input: inputs.UnblockInput) -> types.Agent:
    return cast(
        "types.Agent", takt.unblock(CallerContext.from_info(info), input.to_pydantic())
    )
