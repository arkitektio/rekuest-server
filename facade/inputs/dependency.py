"""Inputs for dependency mapping and resolution."""

from typing import Annotated

import strawberry
from pydantic import BaseModel, Field
from strawberry.experimental import pydantic


class SlotNameInputModel(BaseModel):
    name: str = Field(
        description="The slot as the implementation names it: 'left', or a family's 'rack'."
    )
    slot: str = Field(
        description="The agent's own slot it means: 'tray_a', or a family's 'positions'."
    )


class ActionNameInputModel(BaseModel):
    name: str = Field(description="The method the implementation calls: 'carry'.")
    action: str = Field(description="The agent's action it means, by key: 'transport'.")


class StateNameInputModel(BaseModel):
    name: str = Field(description="The state the implementation reads: 'position'.")
    state: str = Field(
        description="The agent's state it means, by key or interface: 'stage_position'."
    )


class LockNameInputModel(BaseModel):
    name: str = Field(description="The lock the implementation asks for: 'motion'.")
    lock: str = Field(description="The agent's lock it means, by key: 'axes'.")


class ArgNameInputModel(BaseModel):
    method: str = Field(description="The method the implementation calls: 'acquire'.")
    name: str = Field(
        description="The argument as the implementation passes it: 'exposure'."
    )
    arg: str = Field(
        description="The argument of the agent's action it means, by key: 'exposure_ms'."
    )


class MappedAgentInputModel(BaseModel):
    key: str = Field(
        description="The key of the agent to map. This is used to identify the agent in the system."
    )
    agent: str = Field(
        description="The agent ID to map the actions to. This is used to identify the agent in the system."
    )
    # None, not []: the dump drops it, so an assign that pins nothing below reads as it always did.
    dependencies: list["ResolvedDependencyInputModel"] | None = Field(
        default=None,
        description="Overwrites one level down: for the dependencies of the implementations bound on this agent. A dependency key repeats across levels, so an overwrite only ever applies at the level it is given.",
    )
    slots: list[SlotNameInputModel] | None = Field(
        default=None,
        description="Slots of this agent under other names than the implementation's. A name left out means the agent's slot of that name.",
    )
    actions: list[ActionNameInputModel] | None = Field(
        default=None,
        description="Its actions for methods the implementation names otherwise. A method left out means the action it demands.",
    )
    states: list[StateNameInputModel] | None = Field(
        default=None,
        description="Its states for names the implementation reads otherwise. A name left out means the state it demands.",
    )
    locks: list[LockNameInputModel] | None = Field(
        default=None,
        description="Its locks for names the implementation asks for otherwise. A name left out means the lock of that key.",
    )
    args: list[ArgNameInputModel] | None = Field(
        default=None,
        description="The arguments of its actions, where they are called otherwise than the implementation passes them. The value goes over as it is. A name left out means the argument of that key.",
    )


class ResolvedDependencyInputModel(BaseModel):
    key: str = Field(
        description="The key of the dependency to map. This is used to identify the dependency in the system."
    )
    mapped_agents: list[MappedAgentInputModel] = Field(
        description="The list of mapped agents to map to implementations in agents. This is used to identify the mapped agents in the system."
    )
    auto_resolve: bool = Field(
        default=False,
        description="Whether this dependency should be automatically resolved by the system. If true, the system will attempt to find a agent that can resolve this dependency and assign it to the action when the action is assigned. This is used to enable automatic resolution of dependencies without requiring the user to specify a specific agent for the dependency.",
    )


MappedAgentInputModel.model_rebuild()


@pydantic.input(
    SlotNameInputModel,
    description="A slot of the bound agent, under the name the implementation uses for it.",
)
class SlotNameInput:
    name: str
    slot: str


@pydantic.input(
    ActionNameInputModel,
    description="An action of the bound agent, for a method the implementation calls by another name.",
)
class ActionNameInput:
    name: str
    action: str


@pydantic.input(
    StateNameInputModel,
    description="A state of the bound agent, for a state the implementation reads by another name.",
)
class StateNameInput:
    name: str
    state: str


@pydantic.input(
    LockNameInputModel,
    description="A lock of the bound agent, for a lock the implementation asks for by another name.",
)
class LockNameInput:
    name: str
    lock: str


@pydantic.input(
    ArgNameInputModel,
    description="An argument of the bound agent's action, for one the implementation passes by another name.",
)
class ArgNameInput:
    method: str
    name: str
    arg: str


@pydantic.input(
    MappedAgentInputModel,
    description="The input for mapping actions to implementations in a agent.",
)
class MappedAgentInput:
    key: str
    agent: strawberry.ID
    dependencies: (
        list[
            Annotated[
                "ResolvedDependencyInput", strawberry.lazy("facade.inputs.dependency")
            ]
        ]
        | None
    ) = None
    slots: list[SlotNameInput] | None = None
    actions: list[ActionNameInput] | None = None
    states: list[StateNameInput] | None = None
    locks: list[LockNameInput] | None = None
    args: list[ArgNameInput] | None = None


@pydantic.input(
    ResolvedDependencyInputModel,
    description="The input for mapping dependencies to implementations in a agent.",
)
class ResolvedDependencyInput:
    key: str
    mapped_agents: list[MappedAgentInput]
    auto_resolve: bool = False


class DependencyTreeInputModel(BaseModel):
    implementation: str = Field(
        description="The implementation an assign would target."
    )
    dependencies: list[ResolvedDependencyInputModel] | None = Field(
        default=None, description="The overwrites the assign would carry."
    )


@pydantic.input(
    DependencyTreeInputModel,
    description="An assign's dependencies, to resolve without assigning.",
)
class DependencyTreeInput:
    implementation: strawberry.ID
    dependencies: list[ResolvedDependencyInput] | None = None


@strawberry.input
class AutoResolveInput:
    implementation: strawberry.ID


class UpdateResolutionInputModel(BaseModel):
    """Base model for creating a resolution.

    Attributes:
        name: Name of the resolution
        action_demands: List of action demands for the resolution
        state_demands: List of state demands for the resolution
        description: Description of the resolution
        url: URL associated with the resolution
    """

    id: str = Field(
        description="The ID of the resolution. This is used to identify the resolution in the system."
    )
    name: str = Field(
        description="The name of the resolution. This is used to identify the resolution in the system."
    )
    resolved_dependencies: list[ResolvedDependencyInputModel] | None = Field(
        default=None,
        description="The resolved dependencies of the resolution. All other fields will be replaced.",
    )


@pydantic.input(
    UpdateResolutionInputModel,
    description="The input for creating a resolution.",
)
class UpdateResolutionInput:
    id: strawberry.ID
    name: str
    resolved_dependencies: list[ResolvedDependencyInput] | None = None


class CreateResolutionInputModel(BaseModel):
    """Base model for creating a resolution.

    Attributes:
        name: Name of the resolution
        action_demands: List of action demands for the resolution
        state_demands: List of state demands for the resolution
        description: Description of the resolution
        url: URL associated with the resolution
    """

    key: str = Field(
        description="The key of the resolution. This is used to identify the resolution in the system."
    )
    implementation: str = Field(
        description="The implementation ID of the resolution. This is used to identify the resolution in the system."
    )
    name: str = Field(
        description="The name of the resolution. This is used to identify the resolution in the system."
    )
    resolved_dependencies: list[ResolvedDependencyInputModel] | None = Field(
        default=None,
        description="The resolved dependencies of the resolution. This is used to identify the resolution in the system.",
    )


@pydantic.input(
    CreateResolutionInputModel,
    description="The input for creating a resolution.",
)
class CreateResolutionInput:
    key: str
    implementation: strawberry.ID
    name: str
    resolved_dependencies: list[ResolvedDependencyInput] | None = None


class DeleteResolutionInputModel(BaseModel):
    """Base model for deleting a resolution.

    Attributes:
        id: The unique identifier of the resolution to delete
    """

    id: str = Field(description="The ID of the resolution to delete.")


@pydantic.input(
    DeleteResolutionInputModel,
    description="The input for deleting a resolution.",
)
class DeleteResolutionInput:
    id: strawberry.ID
