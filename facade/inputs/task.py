"""Inputs for tasks and the postman lifecycle controls."""

import datetime

import strawberry
from pydantic import BaseModel, ConfigDict, Field, model_validator
from strawberry.experimental import pydantic

from facade import enums, scalars
from facade.inputs.dependency import (
    ResolvedDependencyInput,
    ResolvedDependencyInputModel,
)
from facade.json_types import JSON
from rekuest_core import enums as rcenums
from rekuest_core import scalars as rscalars
from rekuest_core.inputs.models import SlotBindingInputModel
from rekuest_core.inputs.types import SlotBindingInput


class HookInputModel(BaseModel):
    """Base model for hook input data.

    Attributes:
        kind: The type/kind of hook to be executed
        hash: Hash identifier for the hook action
    """

    kind: enums.HookKind = Field(
        description="The kind of the hook. This is used to identify the hook in the system."
    )
    hash: str = Field(
        description="The hash of the hook. This is used to identify the hook in the system."
    )


@pydantic.input(
    HookInputModel,
    description="A hook is a function that is called when a action has reached a specific lifecycle point. Hooks are jsut actions that take a task as input and return a value.",
)
class HookInput:
    kind: enums.HookKind
    hash: rscalars.ActionHash


class StateRequirementInputModel(BaseModel):
    """What the agent's state must hold for a task to run.

    The agent tests it after taking the task's locks and the locks the state requires;
    on a mismatch the task ends FAILED (code STATE_PRECONDITION) and nothing of it runs.
    The server checks only that the state and the path's first member are declared,
    and sends requirements only to an agent that says it tests them.
    """

    state: str = Field(min_length=1, description="The state's interface on the agent.")
    path: str = Field(
        pattern=r"^/",
        description="An RFC 6901 pointer into the state's value, e.g. '/busy' or '/stage/position/0'.",
    )
    operator: rcenums.DescriptorOperator = Field(
        description="How the value at `path` is compared with `value`."
    )
    value: JSON = Field(
        default=None,
        description="What the value is compared with: IN/NOT_IN take a list, LTE/GTE a number, EXISTS true or false.",
    )

    model_config = ConfigDict(extra="forbid")

    @model_validator(mode="after")
    def check_operator_value(self) -> "StateRequirementInputModel":
        """Operator and value agree, as for a port's requires."""
        operator, value, where = self.operator, self.value, f"{self.state}{self.path}"
        if operator in (
            rcenums.DescriptorOperator.IN,
            rcenums.DescriptorOperator.NOT_IN,
        ) and not isinstance(value, list):
            raise ValueError(
                f"state requirement {where!r}: {operator.value} needs a list value"
            )
        if operator in (
            rcenums.DescriptorOperator.LTE,
            rcenums.DescriptorOperator.GTE,
        ) and (isinstance(value, bool) or not isinstance(value, (int, float))):
            raise ValueError(
                f"state requirement {where!r}: {operator.value} needs a numeric value"
            )
        if (
            operator == rcenums.DescriptorOperator.EXISTS
            and value is not None
            and not isinstance(value, bool)
        ):
            raise ValueError(
                f"state requirement {where!r}: EXISTS takes no value or a boolean"
            )
        return self


@pydantic.input(
    StateRequirementInputModel,
    description="What the agent's state must hold for the task to run: the value at `path` (an RFC 6901 pointer into the state `state`) compared with `value` by `operator`. The agent tests it with the task's locks held; on a mismatch the task ends FAILED with code STATE_PRECONDITION and nothing of it runs.",
)
class StateRequirementInput:
    state: str
    path: str
    operator: rcenums.DescriptorOperator
    value: rscalars.Arg | None = None


class ResourceInputModel(BaseModel):
    """What a task occupies: a booking profile by id, an agent (a person, a thing), or a structure
    object (``@mikro/setup`` ``1``)."""

    resource: str | None = Field(default=None, description="A booking profile by id")
    agent: str | None = Field(
        default=None, description="An agent by id: a person, a thing, an instrument"
    )
    identifier: str | None = Field(
        default=None,
        pattern=r"^@[^/\s]+/[^/\s]+$",
        description="The structure identifier, e.g. @mikro/setup",
    )
    object: str | None = Field(
        default=None, min_length=1, description="The object's id within its structure"
    )
    must_confirm: bool = Field(
        default=False,
        description="A person: hold the task at its time unless they accepted",
    )
    accepted: bool = Field(
        default=False,
        description="A person: book them as accepted (coordinators only: a roster)",
    )

    @model_validator(mode="after")
    def _one(self) -> "ResourceInputModel":
        if (self.identifier is None) != (self.object is None):
            raise ValueError("An identifier goes with an object")
        named = [self.resource, self.agent, self.identifier]
        if sum(n is not None for n in named) != 1:
            raise ValueError(
                "Give a resource, an agent, or an identifier and an object"
            )
        return self


@pydantic.input(
    ResourceInputModel,
    description="What a task occupies while it runs: a booking profile, an agent (a person: asked; a thing), or a structure object (the profile linking it, if one does).",
)
class ResourceInput:
    resource: strawberry.ID | None = None
    agent: strawberry.ID | None = None
    identifier: str | None = None
    object: strawberry.ID | None = None
    must_confirm: bool | None = False
    accepted: bool | None = False


class TaskTriggerInputModel(BaseModel):
    """What a signal does to the task it is added to."""

    kind: enums.SignalKind = Field(description="The signal kind it reacts to")
    identifier: str = Field(
        min_length=1,
        description="The structure identifier it reacts to, e.g. @mikro/entity",
    )
    about: str = Field(
        min_length=1,
        description="What the signal must be about: `resource` (a thing the task books) or an argument key (the object in it, also nested in a list or model)",
    )
    conditions: list[JSON] | None = Field(
        default=None,
        description="Descriptor conditions the signal must meet (requires-style: key, operator, value)",
    )
    reaction: enums.TaskTriggerReaction = Field(description="What it does to the task")
    #: Filled by this server from ``conditions`` before takt sees it; never from a client.
    compiled_jsonpath: str | None = Field(default=None, exclude=False)


@pydantic.input(
    TaskTriggerInputModel,
    description="What a signal does to the task: hold, reassign, cancel, interrupt or pause it.",
)
class TaskTriggerInput:
    kind: enums.SignalKind
    identifier: str
    about: str
    conditions: rscalars.AnyDefault | None = None
    reaction: enums.TaskTriggerReaction


class AssignInputModel(BaseModel):
    """Base model for assigning arguments to an action.

    Attributes:
        action: Optional action ID to assign to
        implementation: Optional implementation ID for direct assignment
        agent: Optional agent ID for direct assignment
        action_hash: Optional hash of the action for identification
        interface: Optional interface of the implementation
        hooks: Optional list of hooks for the task
        args: Dictionary of arguments/ports and values
        reference: Unique reference identifier for the task
        parent: Optional parent ID of the task
        step: Whether the task should step to breakpoints
    """

    action: str | None = Field(default=None, description="The action ID to assign to")
    dependency: str | None = Field(
        default=None,
        description="The dependency key.method to assign when running inside a resolved task",
    )
    resolution: str | None = Field(
        default=None,
        description="The resolution ID to assign to when assining to a implementation with dependencies",
    )  # if assining to a implementation with dependencies
    implementation: str | None = Field(
        default=None,
        description="The implementation ID to assign to when directly assingint to a implementation",
    )
    agent: str | None = Field(
        default=None,
        description="The agent ID to assign to when directly assingint to a implementation",
    )
    action_hash: str | None = Field(
        default=None,
        description="The hash of the action. This is used to identify the action in the system.",
    )
    method: str | None = Field(
        default=None,
        description="The method key to assign when running inside a resolved task",
    )
    interface: str | None = Field(
        default=None,
        description="The interface of the implementation. Only ussable if you also set agent",
    )
    hooks: list[HookInputModel] | None = Field(
        default=None,
        description="The hooks of the task. This is used to identify the task in the system.",
    )
    args: dict[str, JSON] = Field(
        description="The args of the task. Its a dictionary of ports and values"
    )
    reference: str | None = Field(
        default=None,
        description="The reference of the task. This is used to identify the task in the system.",
    )
    parent: str | None = Field(
        default=None,
        description="The parent ID of the task. This is used to identify the task in the system.",
    )
    parent_step: int | None = Field(
        default=None,
        description="The parent's step this child takes (agent-socket assigns of numbering agents). Idempotent on (parent, parent_step). Not exposed on the GraphQL assign, which creates roots only.",
    )
    call_key: str | None = Field(
        default=None,
        description="What the parent calls this child. Idempotent on (parent, call_key), checked before (parent, parent_step). Agent-socket assigns only.",
    )
    capture: bool | None = Field(
        default=None, description="Whether to capture the task."
    )
    dependencies: list[ResolvedDependencyInputModel] | None = Field(
        default=None,
        description="The dependencies of the task. This maps dependency keys to implementation IDs.",
    )
    slot_bindings: list[SlotBindingInputModel] | None = Field(
        default=None,
        description="The slot picked for each slot param of the implementation; every one must be.",
    )
    step: bool | None = Field(
        default=None,
        description="Whether the task should step. Ie. go to the next breakpoint",
    )
    not_before: datetime.datetime | None = Field(
        default=None,
        description="Hold the task back until then: it is persisted now but only dispatched once due. A time in the past (or none) dispatches immediately.",
    )
    policy: enums.TaskPolicy | None = Field(
        default=None,
        description="Whether the work the agents ask for under this task waits for a person: ASK (the default) holds every child an agent assigns until someone approves it, AUTO runs it without asking (auto-mode). Honoured on a root only: a child always takes its parent's.",
    )
    state_requires: list[StateRequirementInputModel] | None = Field(
        default=None,
        description="What the agent's state must hold for the task to run. Refused unless the agent says it tests them, and for a state or path its declaration does not have.",
    )
    on_lost: enums.OnLost | None = Field(
        default=None,
        description="What to do with the task should its agent be lost while it runs: FAIL, RESUME (workflows) or RESTART (idempotent actions). Not set, a workflow resumes from what it recorded and anything else ends LOST.",
    )
    max_resumes: int | None = Field(
        default=None,
        ge=0,
        description="How often the task may be sent again (resumed or restarted) after its agent was lost, before it ends LOST after all. Not set, the server's own limit applies; 0 is never.",
    )
    space: str | None = Field(
        default=None,
        description="The space (in the caller's organization) the run is started in: where a client draws the action's overlay over the placed agents (`Task.space`). Only a UI reads it; nothing runs differently. Honoured on a root only.",
    )
    duration_seconds: int | None = Field(
        default=None,
        ge=1,
        description="How long the task is expected to take, in seconds. Not set, the implementation's estimate (else an hour) for a scheduled task.",
    )
    remind_before_seconds: int | None = Field(
        default=None,
        ge=0,
        description="A scheduled task reminds this long before it starts (an UPCOMING log event its caller and doer see). Not set, 15 minutes; 0 never.",
    )
    resources: list[ResourceInputModel] | None = Field(
        default=None,
        description="What the task occupies while it runs (e.g. a setup): booked for its time. A booking is scheduling, not enforcement.",
    )
    schedule_policy: enums.SchedulePolicy | None = Field(
        default=None,
        description="What to do when something it books is taken and it should run now: NOW_ONLY (the default) refuses, ALLOW_SCHEDULE schedules it at the first time everything is free.",
    )
    triggers: list[TaskTriggerInputModel] | None = Field(
        default=None,
        description="What signals do to this task: hold it, reassign, cancel, interrupt or pause it. More can be added later.",
    )


@pydantic.input(
    AssignInputModel,
    description="The input for assigning args to a action. A GraphQL assign is a ROOT by definition — children are created only over the agent socket (AssignRequest, where parent is mandatory) and by server-internal paths like init hooks, so parent/dependency/method are deliberately absent here.",
)
class AssignInput:
    action: strawberry.ID | None = None
    implementation: strawberry.ID | None = None
    agent: strawberry.ID | None = None
    action_hash: rscalars.ActionHash | None = None
    interface: str | None = None
    resolution: strawberry.ID | None = None
    hooks: list[HookInput] | None = strawberry.field(default_factory=list)
    capture: bool = False
    args: scalars.Args
    reference: str | None = None
    step: bool | None = False
    dependencies: list[ResolvedDependencyInput] | None = None
    slot_bindings: list[SlotBindingInput] | None = None
    not_before: datetime.datetime | None = None
    policy: enums.TaskPolicy | None = None
    state_requires: list[StateRequirementInput] | None = None
    on_lost: enums.OnLost | None = None
    max_resumes: int | None = None
    space: strawberry.ID | None = None
    duration_seconds: int | None = None
    remind_before_seconds: int | None = None
    resources: list[ResourceInput] | None = None
    schedule_policy: enums.SchedulePolicy | None = None
    triggers: list[TaskTriggerInput] | None = None


class RescheduleInputModel(BaseModel):
    """Move a scheduled task that has not been dispatched yet."""

    task: str = Field(description="The scheduled task")
    not_before: datetime.datetime = Field(description="When it should run instead")
    duration_seconds: int | None = Field(
        default=None, ge=1, description="A new duration, in seconds; not set keeps it"
    )


@pydantic.input(RescheduleInputModel, description="Move a scheduled task.")
class RescheduleInput:
    task: strawberry.ID
    not_before: datetime.datetime
    duration_seconds: int | None = None


class ReassignInputModel(BaseModel):
    """Give a scheduled task that has not been dispatched yet to another agent."""

    task: str = Field(description="The scheduled task")
    agent: str | None = Field(
        default=None,
        description="The agent to take it: its implementation of the task's action",
    )
    implementation: str | None = Field(
        default=None, description="The implementation to take it, of the task's action"
    )


@pydantic.input(
    ReassignInputModel,
    description="Give a scheduled task to another agent (name an agent or an implementation).",
)
class ReassignInput:
    task: strawberry.ID
    agent: strawberry.ID | None = None
    implementation: strawberry.ID | None = None


class AddTaskTriggerInputModel(BaseModel):
    """Add a trigger to a task that is not done."""

    task: str = Field(description="The task")
    trigger: TaskTriggerInputModel


@pydantic.input(AddTaskTriggerInputModel, description="Add a trigger to a task.")
class AddTaskTriggerInput:
    task: strawberry.ID
    trigger: TaskTriggerInput


class CancelInputModel(BaseModel):
    """Base model for canceling a task.

    Attributes:
        task: ID of the task to cancel
    """

    task: str = Field(description="The task ID to cancel")


@pydantic.input(CancelInputModel, description="The input for canceling a task.")
class CancelInput:
    task: strawberry.ID


class PauseInputModel(BaseModel):
    """Base model for pausing a task.

    Attributes:
        task: ID of the task to pause
    """

    task: str = Field(description="The task ID to pause")


@pydantic.input(PauseInputModel, description="The input for pausing a task.")
class PauseInput:
    task: strawberry.ID


class CollectInputModel(BaseModel):
    """Base model for collecting shelved items from drawers.

    Attributes:
        drawers: List of drawer IDs to collect from
    """

    drawers: list[str] = Field(
        description="The drawers to collect: each an ID or a resource ID (as agent-minted drawers are referenced), within the caller's organization"
    )


@pydantic.input(
    CollectInputModel,
    description="The input for collecting a shelved item in a drawer.",
)
class CollectInput:
    drawers: list[strawberry.ID]


class ResumeInputModel(BaseModel):
    """Base model for resuming a paused task.

    Attributes:
        task: ID of the task to resume
        step: resume only to the next breakpoint (the equivalent of the old step instruction)
    """

    task: str = Field(description="The task ID to resume")
    step: bool = Field(
        default=False,
        description="Resume only until the next breakpoint instead of running on freely.",
    )


@pydantic.input(ResumeInputModel, description="The input for resuming a task.")
class ResumeInput:
    task: strawberry.ID
    step: bool = False


class InquireInputModel(BaseModel):
    """Base model for asking about a task.

    Attributes:
        task: ID of the task to ask about
    """

    task: str = Field(description="The task to ask about: one the caller assigned")


@pydantic.input(InquireInputModel, description="The input for asking about a task.")
class InquireInput:
    task: strawberry.ID


class DecideInputModel(BaseModel):
    """Base model for answering a held task.

    Attributes:
        task: ID of the held task
        approved: whether it may go on
        answer: what the person says along with it
    """

    task: str = Field(
        description="The held task: a child an agent asked for, or a task that holds itself"
    )
    approved: bool = Field(
        description="Approve (the child runs; a task's own hold carries on approved) or deny (the child ends DENIED without running; a task's own hold carries on denied)"
    )
    answer: str | None = Field(
        default=None,
        description="What the person says with the decision. A child gets it as its Assign's message; a task's own hold gets it back.",
    )
    values: dict[str, JSON] | None = Field(
        default=None,
        description="The answer through the blok a task asks with (a hold on a blok), by the blok's returns, and checked against them. Only an approved ask takes them.",
    )
    remember: enums.HoldRemember | None = Field(
        default=None,
        description="Keep the approval as an allowance on the user's auto list, so the action is not asked for again: for the rest of this run (RUN), whenever the same action asks (ASKER), or whoever asks (ALWAYS). Only the approval of a child an agent asked for takes it. What else of the run waits for the same answer is released.",
    )


@pydantic.input(DecideInputModel, description="The input for deciding a held task.")
class DecideInput:
    task: strawberry.ID
    approved: bool
    answer: str | None = None
    values: scalars.Args | None = None
    remember: enums.HoldRemember | None = None


class AllowActionInputModel(BaseModel):
    """Base model for putting an action on the caller's auto list."""

    action: str = Field(
        description="The action that runs without asking, in every version of it"
    )
    asker: str | None = Field(
        default=None,
        description="The action that may ask for it, in every version of it; none for whoever asks",
    )


@pydantic.input(
    AllowActionInputModel,
    description="Put an action on your auto list: under your runs an agent that asks for it gets it without a hold.",
)
class AllowActionInput:
    action: strawberry.ID
    asker: strawberry.ID | None = None


class RevokeAllowanceInputModel(BaseModel):
    """Base model for taking an allowance off the caller's auto list."""

    id: str = Field(description="The allowance to remove")


@pydantic.input(
    RevokeAllowanceInputModel,
    description="Take an allowance off your auto list: the action is asked for again.",
)
class RevokeAllowanceInput:
    id: strawberry.ID


class InterruptInputModel(BaseModel):
    """Base model for interrupting a task.

    Attributes:
        task: ID of the task to interrupt
    """

    task: str = Field(description="The task ID to interrupt")


@pydantic.input(InterruptInputModel, description="The input for interrupting a task.")
class InterruptInput:
    task: strawberry.ID
