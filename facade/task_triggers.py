"""Task triggers, as this server writes them (RFC-1, part 4; :mod:`facade.models.task_trigger`).

takt matches signals to them and reacts; this server compiles their conditions and owns the rows
added after an assign. The task's caller may add or remove them, and a coordinator anyone's.
"""

from pydantic import TypeAdapter

from facade import inputs, models
from facade.caller_context import CallerContext
from facade.descriptors import compile_descriptors_to_jsonpath
from rekuest.contract import ADMIN, COORDINATOR
from rekuest_core.inputs.models import RequiresInputModel

_CONDITIONS = TypeAdapter(list[RequiresInputModel])


def compiled(trigger: inputs.TaskTriggerInputModel) -> inputs.TaskTriggerInputModel:
    """``trigger`` with its conditions checked and compiled; ``ValueError`` on a malformed one."""
    parsed = _CONDITIONS.validate_python(trigger.conditions or [])
    return trigger.model_copy(
        update={
            "conditions": [c.model_dump(mode="json") for c in parsed],
            "compiled_jsonpath": compile_descriptors_to_jsonpath(parsed),
        }
    )


def _may_change(context: CallerContext, task: models.Task) -> None:
    if task.caller is None or task.caller.organization_id != getattr(
        context.organization, "pk", None
    ):
        raise PermissionError("The task is not in your organization.")
    if task.caller.user_id != context.user.pk and not (
        {COORDINATOR, ADMIN} & set(context.roles)
    ):
        raise PermissionError(
            f"Only the task's caller, or a {COORDINATOR}, may change its triggers."
        )


def add(
    context: CallerContext, input: inputs.AddTaskTriggerInputModel
) -> models.TaskTrigger:
    """Add a trigger to a task that is not done."""
    task = models.Task.objects.select_related("caller", "action").get(pk=input.task)
    _may_change(context, task)
    if task.is_done:
        raise ValueError("The task is done: nothing can change it any more.")
    trigger = compiled(input.trigger)
    keys = {port.get("key") for port in task.action.args or []}
    if trigger.about != "resource" and trigger.about not in keys:
        raise ValueError(
            f"A task trigger is about `resource` or one of the action's arguments, not {trigger.about!r}."
        )
    return models.TaskTrigger.objects.create(
        task=task,
        kind=trigger.kind.value,
        identifier=trigger.identifier,
        about=trigger.about,
        conditions=trigger.conditions or [],
        compiled_jsonpath=trigger.compiled_jsonpath,
        reaction=trigger.reaction.value,
        created_by=context.caller(),
    )


def remove(context: CallerContext, trigger: str) -> str:
    """Remove a task's trigger; its id."""
    found = models.TaskTrigger.objects.select_related("task__caller").get(pk=trigger)
    _may_change(context, found.task)
    found.delete()
    return trigger
