"""GraphQL object types for the facade app, split into domain submodules.

This ``__init__`` re-exports every public type so the established
``from facade import types`` / ``types.X`` access keeps working.

Because the types densely cross-reference each other (e.g. ``Agent`` references
``Task``), the submodules use
``from __future__ import annotations`` so no annotation is evaluated at import
time (avoiding import cycles). At the bottom of this module every public type is
injected into each submodule's globals, so that the string forward references
resolve against the defining module's namespace when Strawberry builds the schema.
"""

from . import (
    action,
    agent,
    auth,
    blok,
    demand,
    dependency,
    implementation,
    module,
    schedule,
    script,
    session,
    shelve,
    staged_blok,
    state,
    structure,
    task,
    testcase,
    threed,
    toolbox,
    trigger,
    wiregram,
)
from .action import Action
from .agent import Agent, AgentRange, Lock
from .asset import (
    AgentAsset,
    Asset,
    AssetPolicy,
    AssetUploadGrant,
    ImagePolicy,
    ModelPolicy,
    ModelStats,
)
from .auth import App, Caller, Client, Device, Organization, Release, User
from .base import build_prescoped_queryset
from .blok import (
    ActionBlok,
    Blok,
    BlokAgentMapping,
    BlokDependency,
    BlokEdit,
    BlokRevision,
    MaterializedBlok,
    RevisionDependency,
)
from .booking import Booking
from .demand import (
    ActionDemand,
    ActionDemandModel,
    ActionDependency,
    StateDemand,
    StateDemandModel,
    StateDependency,
)
from .dependency import (
    AgentMapping,
    Dependency,
    DependencyTree,
    ImplementationMapping,
    Resolution,
    ResolvedAgentDependency,
    ResolvedDependency,
)
from .implementation import Implementation, ImplementationInteraction
from .module import BaseCatalog, Module
from .resource import Opening, Resource, ResourceBlock, Thing, ThingSource
from .schedule import Schedule
from .script import Script, ScriptDependency, ScriptFunction, ScriptRevision
from .session import Session, SessionBoundary, TaskBoundary
from .shelve import MemoryDrawer, MemoryShelve
from .staged_blok import StagedBlok
from .state import (
    JSONPatch,
    Patch,
    Snapshot,
    State,
    StateDefinition,
)
from .stats import (
    ActionStats,
    AgentStats,
    TaskStats,
    action_stats,
    agent_stats,
    task_stats,
)
from .structure import (
    HostedStructure,
    Interface,
    PortUsage,
    Service,
    Structure,
    StructureDescriptor,
    StructurePackage,
)
from .supervisor import Supervisor, supervisors
from .task import (
    ActionAllowance,
    Task,
    TaskEvent,
    TaskInquiry,
    TaskInstruct,
)
from .task_trigger import TaskTrigger
from .testcase import TestCase, TestResult
from .threed import Body, Placement, Slot, Space, TaughtRoute
from .toolbox import Collection, Protocol, Shortcut, ShortcutBinding, Toolbox
from .trigger import Firing, Signal, SignalDeclaration, Trigger
from .wiregram import Wiregram

__all__ = [
    "build_prescoped_queryset",
    "Action",
    "ActionStats",
    "action_stats",
    "AgentStats",
    "agent_stats",
    "ActionDemand",
    "ActionDependency",
    "ActionDemandModel",
    "StateDemand",
    "StateDependency",
    "StateDemandModel",
    "User",
    "Device",
    "App",
    "Release",
    "Client",
    "Organization",
    "Caller",
    "Schedule",
    "Signal",
    "Firing",
    "Wiregram",
    "Script",
    "ScriptDependency",
    "ScriptFunction",
    "ScriptRevision",
    "StagedBlok",
    "SignalDeclaration",
    "Trigger",
    "Collection",
    "Protocol",
    "Toolbox",
    "Shortcut",
    "ShortcutBinding",
    "Dependency",
    "ResolvedDependency",
    "Resolution",
    "ImplementationMapping",
    "AgentMapping",
    "DependencyTree",
    "ResolvedAgentDependency",
    "Implementation",
    "ImplementationInteraction",
    "Lock",
    "Agent",
    "MemoryShelve",
    "MemoryDrawer",
    "Task",
    "Booking",
    "TaskTrigger",
    "TaskInquiry",
    "TaskStats",
    "task_stats",
    "Supervisor",
    "supervisors",
    "TaskEvent",
    "TaskInstruct",
    "ActionAllowance",
    "TestCase",
    "TestResult",
    "Module",
    "BaseCatalog",
    "Blok",
    "BlokDependency",
    "MaterializedBlok",
    "BlokAgentMapping",
    "BlokEdit",
    "BlokRevision",
    "RevisionDependency",
    "StateDefinition",
    "State",
    "JSONPatch",
    "Patch",
    "Snapshot",
    "StructurePackage",
    "Interface",
    "Service",
    "Structure",
    "StructureDescriptor",
    "HostedStructure",
    "PortUsage",
    "TaskBoundary",
    "SessionBoundary",
    "Session",
    "Asset",
    "AgentAsset",
    "AssetPolicy",
    "AssetUploadGrant",
    "ImagePolicy",
    "ModelPolicy",
    "ModelStats",
    "Opening",
    "Resource",
    "ResourceBlock",
    "Thing",
    "ThingSource",
    "Slot",
    "TaughtRoute",
    "Space",
    "ActionBlok",
    "Placement",
    "AgentRange",
    "Body",
]

# --- Forward-reference resolution -------------------------------------------------
# Inject every public type into each submodule's namespace so that the string
# forward references in their annotations resolve when Strawberry builds the schema.
_SUBMODULES = (
    action,
    agent,
    schedule,
    script,
    wiregram,
    trigger,
    task,
    auth,
    blok,
    module,
    demand,
    dependency,
    implementation,
    session,
    shelve,
    staged_blok,
    state,
    structure,
    testcase,
    threed,
    toolbox,
)
_EXPORTED = {name: globals()[name] for name in __all__}
for _submodule in _SUBMODULES:
    for _name, _obj in _EXPORTED.items():
        setattr(_submodule, _name, _obj)
