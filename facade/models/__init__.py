"""Django ORM models for the facade app, split into domain submodules.

This ``__init__`` imports every model so Django's app registry discovers them, and
re-exports them so both ``from facade import models`` / ``models.X`` and the
``from facade.models import X`` direct-symbol imports keep working. Cross-submodule
foreign keys use string references (``"Action"``) which Django resolves via the app
registry, so submodule import order does not matter.
"""

from .action import (
    Action,
    ActionLivenessDirty,
    ArgPort,
    BasePort,
    ReturnPort,
)
from .agent import (
    Agent,
    Command,
    CommandCursor,
    Lock,
    LockRequest,
    MemoryDrawer,
    MemoryShelve,
)
from .asset import AgentAsset, Asset
from .blok import (
    ActionBlok,
    Blok,
    BlokAgentMapping,
    BlokArgPort,
    BlokDependency,
    BlokRevision,
    MaterializedBlok,
)
from .booking import Booking
from .caller import Caller
from .catalog import (
    Collection,
    Module,
    Protocol,
    Shortcut,
    ShortcutBinding,
    Toolbox,
)
from .implementation import (
    Dependency,
    Implementation,
    ImplementationFit,
    ImplementationInteraction,
    InteractionRole,
    Resolution,
    ResolvedDependency,
)
from .live_blok import LiveBlok
from .resource import Resource, ResourceBlock, Thing
from .schedule import Schedule
from .script import Script, ScriptRevision
from .session import CallerSession, SweepBeat
from .signal import Firing, ObjectDescriptors, Signal, SignalDeclaration, Trigger
from .staged_blok import StagedBlok
from .state import (
    Patch,
    Session,
    Snapshot,
    State,
    StateDefinition,
)
from .structure import Descriptor, Service, StructureDeclaration
from .task import (
    ActionAllowance,
    Task,
    TaskEvent,
    TaskInstruct,
)
from .task_trigger import TaskTrigger
from .testcase import TestCase, TestResult
from .threed import Body, Placement, Slot, Space, TaughtRoute
from .wiregram import Wiregram

__all__ = [
    # booking
    "Booking",
    "Resource",
    "ResourceBlock",
    "Thing",
    "Slot",
    "TaughtRoute",
    "TaskTrigger",
    # caller
    "Caller",
    # caller sessions (takt /session)
    "CallerSession",
    "SweepBeat",
    # schedule
    "Schedule",
    # signals
    "ObjectDescriptors",
    "Signal",
    "Descriptor",
    "Firing",
    "Wiregram",
    "SignalDeclaration",
    "Trigger",
    # scripts
    "Script",
    "ScriptRevision",
    # drafts
    "StagedBlok",
    # structures
    "Service",
    "StructureDeclaration",
    # catalog
    "Collection",
    "Protocol",
    "Module",
    "Toolbox",
    "Shortcut",
    "ShortcutBinding",
    # action
    "Action",
    "ActionLivenessDirty",
    "BasePort",
    "ArgPort",
    "ReturnPort",
    # agent
    "Lock",
    "LockRequest",
    "Agent",
    "Command",
    "CommandCursor",
    "MemoryShelve",
    "MemoryDrawer",
    # implementation
    "Dependency",
    "Resolution",
    "ResolvedDependency",
    "Implementation",
    "ImplementationFit",
    "ImplementationInteraction",
    "InteractionRole",
    # task
    "Task",
    "TaskEvent",
    "TaskInstruct",
    "ActionAllowance",
    # testcase
    "TestCase",
    "TestResult",
    # state
    "StateDefinition",
    "State",
    "Session",
    "Patch",
    "Snapshot",
    # blok
    "ActionBlok",
    "Blok",
    "BlokDependency",
    "MaterializedBlok",
    "BlokAgentMapping",
    "BlokArgPort",
    "BlokRevision",
    "LiveBlok",
    # threed
    "Asset",
    "AgentAsset",
    "Space",
    "Placement",
    "Body",
    # signals (connected on import)
    "signals",
]

import facade.signals as signals  # noqa: E402,F401
