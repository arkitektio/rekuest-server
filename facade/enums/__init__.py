"""GraphQL enums and Django ``TextChoices`` for the facade app.

Split into domain submodules. This ``__init__`` re-exports every public enum so
the established ``from facade import enums`` / ``enums.X`` access keeps working.
"""

from .action import (
    ActionAvailability,
    ActionKindChoices,
    ActionScope,
    DemandKind,
    EffectsChoices,
    ExecutionChoices,
    HookKind,
)
from .agent import (
    AgentEventChoices,
    AgentKind,
)
from .blok import (
    MaterializationScope,
    MaterializationScopeChoices,
    TaskBlokEnd,
    TaskBlokRole,
    TaskBlokRoleChoices,
    TaskBlokStatus,
)
from .log import LogLevel, LogLevelChoices
from .signal import (
    FiringOutcome,
    FiringOutcomeChoices,
    ScheduleOverlap,
    ScheduleOverlapChoices,
    SignalKind,
    SignalKindChoices,
)
from .state import JSONPatchOperation
from .task import (
    HoldRemember,
    MoveOutcome,
    OnLost,
    SchedulePolicy,
    TaskEventChoices,
    TaskEventKind,
    TaskInstructChoices,
    TaskInstructKind,
    TaskPolicy,
    TaskPolicyChoices,
    TaskStatus,
    TaskTriggerReaction,
    TaskTriggerReactionChoices,
)

__all__ = [
    # signal
    "SignalKind",
    "SignalKindChoices",
    "FiringOutcome",
    "FiringOutcomeChoices",
    "ScheduleOverlap",
    "ScheduleOverlapChoices",
    # action
    "ActionAvailability",
    "ActionKindChoices",
    "ActionScope",
    "DemandKind",
    "EffectsChoices",
    "ExecutionChoices",
    "HookKind",
    # blok
    "MaterializationScope",
    "MaterializationScopeChoices",
    "TaskBlokEnd",
    "TaskBlokRole",
    "TaskBlokRoleChoices",
    "TaskBlokStatus",
    # agent
    "AgentEventChoices",
    "AgentKind",
    # task
    "TaskEventChoices",
    "TaskEventKind",
    "TaskInstructChoices",
    "TaskInstructKind",
    "HoldRemember",
    "MoveOutcome",
    "TaskStatus",
    "OnLost",
    "SchedulePolicy",
    "TaskTriggerReaction",
    "TaskTriggerReactionChoices",
    "TaskPolicy",
    "TaskPolicyChoices",
    # log
    "LogLevel",
    "LogLevelChoices",
    # state
    "JSONPatchOperation",
]
