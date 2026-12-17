from enum import Enum

import strawberry


@strawberry.enum(description="The kind of action.")
class ActionKind(str, Enum):
    FUNCTION = "FUNCTION"
    GENERATOR = "GENERATOR"


@strawberry.enum(
    description="The kind of a port: its structural type. Decides which of children, identifier and choices the port must, may or must not carry (see docs/design/ports.md)."
)
class PortKind(str, Enum):
    INT = "INT"
    STRING = "STRING"
    STRUCTURE = "STRUCTURE"
    LIST = "LIST"
    BOOL = "BOOL"
    DICT = "DICT"
    FLOAT = "FLOAT"
    DATE = "DATE"
    UNION = "UNION"
    ENUM = "ENUM"
    MODEL = "MODEL"
    MEMORY_STRUCTURE = "MEMORY_STRUCTURE"
    INTERFACE = "INTERFACE"
    QUANTITY = "QUANTITY"
    CALLBACK = "CALLBACK"
    ASSET = "ASSET"
    BINDING = "BINDING"


CATALOG_ONLY_KINDS = frozenset({PortKind.CALLBACK, PortKind.ASSET, PortKind.BINDING})
"""Kinds only a catalog types a prop by; no agent port (action, state, local, demand) declares them."""


# Per-member SDL descriptions. Set on the strawberry definition rather than via
# ``strawberry.enum_value`` so the Python-side values stay plain strings (pydantic and the
# relational matcher compare ``kind.value``).
_PORT_KIND_DESCRIPTIONS = {
    "INT": "An integer. No children; choices optional.",
    "STRING": "A string. No children; choices optional.",
    "STRUCTURE": "A reference to an object held by a service, typed by `identifier` (@package/key, required). Values are ids. No children.",
    "LIST": "A list; exactly one child describes the item type (conventionally keyed '...').",
    "BOOL": "A boolean. No children.",
    "DICT": "A string-keyed map. One child keyed '...' describes a homogeneous value type; several named children describe the known keys.",
    "FLOAT": "A floating point number. No children; choices optional.",
    "DATE": "An ISO-8601 date or datetime string. No children.",
    "UNION": "One of several variants; at least two children, each a variant.",
    "ENUM": "One of a fixed set of values; `choices` required.",
    "MODEL": "An object with named fields; at least one child per field, `identifier` optional.",
    "MEMORY_STRUCTURE": "A reference to an object that lives in the agent's memory, typed by `identifier` (required). Makes the action LOCAL-scoped. No children.",
    "INTERFACE": "A reference to any object implementing an interface, typed by `identifier` (required). No children.",
    "QUANTITY": "A physical quantity with a unit; `reference_unit` required, `dimension` derived. No children.",
    "CALLBACK": "A catalog prop that holds a call (onClick); its children are the payload it is called with. Never an agent's port.",
    "ASSET": "A catalog prop that names a file an app registered (`self.assets.<name>`). No children. Never an agent's port.",
    "BINDING": "A catalog prop that reads and writes a local (`bind`); its one child, keyed '...', is what it writes. Never an agent's port.",
}
for _port_kind_value in PortKind.__strawberry_definition__.values:
    _port_kind_value.description = _PORT_KIND_DESCRIPTIONS[_port_kind_value.name]


@strawberry.enum(
    description="The kind of a blok local: a port kind (never CALLBACK, ASSET or BINDING, which only a catalog types by), or ANY (an untyped value, which skips the bind and argument kind checks). No action port is ever ANY."
)
class LocalKind(str, Enum):
    INT = "INT"
    STRING = "STRING"
    STRUCTURE = "STRUCTURE"
    LIST = "LIST"
    BOOL = "BOOL"
    DICT = "DICT"
    FLOAT = "FLOAT"
    DATE = "DATE"
    UNION = "UNION"
    ENUM = "ENUM"
    MODEL = "MODEL"
    MEMORY_STRUCTURE = "MEMORY_STRUCTURE"
    INTERFACE = "INTERFACE"
    QUANTITY = "QUANTITY"
    ANY = "ANY"


_LOCAL_KIND_DESCRIPTIONS = {
    **_PORT_KIND_DESCRIPTIONS,
    "ANY": "An untyped value: nothing gave the local a kind. A path below it is taken as written.",
}
for _local_kind_value in LocalKind.__strawberry_definition__.values:
    _local_kind_value.description = _LOCAL_KIND_DESCRIPTIONS[_local_kind_value.name]


@strawberry.enum(description="The kind of assign widget.")
class AssignWidgetKind(str, Enum):
    SEARCH = "SEARCH"
    CHOICE = "CHOICE"
    SLIDER = "SLIDER"
    CUSTOM = "CUSTOM"
    BLOK = "BLOK"
    STRING = "STRING"
    STATE_CHOICE = "STATE_CHOICE"
    PROXY = "PROXY"


@strawberry.enum(description="The kind of return widget.")
class ReturnWidgetKind(str, Enum):
    CHOICE = "CHOICE"
    CUSTOM = "CUSTOM"


@strawberry.enum(description="The kind of effect.")
class EffectKind(str, Enum):
    MESSAGE = "MESSAGE"
    HIDE = "HIDE"
    CUSTOM = "CUSTOM"


@strawberry.enum(
    description="What running an implementation again would do to the world. Purely informational: shown to whoever decides about a lost task."
)
class Effects(str, Enum):
    NONE = "NONE"
    REPEATABLE = "REPEATABLE"
    UNKNOWN = "UNKNOWN"
    IRREVERSIBLE = "IRREVERSIBLE"


@strawberry.enum(
    description="How an implementation runs: a WORKFLOW may call other actions and is resumed from its journal when its agent dies; a PLAIN one's task ends LOST."
)
class Execution(str, Enum):
    PLAIN = "PLAIN"
    WORKFLOW = "WORKFLOW"


@strawberry.enum(description="The kind of action scope.")
class ActionScope(str, Enum):
    GLOBAL = "GLOBAL"
    LOCAL = "LOCAL"
    BRIDGE_GLOBAL_TO_LOCAL = "BRIDGE_GLOBAL_TO_LOCAL"
    BRIDGE_LOCAL_TO_GLOBAL = "BRIDGE_LOCAL_TO_GLOBAL"


@strawberry.enum(
    description="The operator of a requires/provides descriptor: how a port's constraint compares the object's value at `key` with `value`."
)
class DescriptorOperator(str, Enum):
    MATCHES = "MATCHES"
    EXISTS = "EXISTS"
    LTE = "LTE"
    GTE = "GTE"
    EQUALS = "EQUALS"
    CONTAINS = "CONTAINS"
    NOT_EQUALS = "NOT_EQUALS"
    IN = "IN"
    NOT_IN = "NOT_IN"


# Requires and provides descriptors share one operator vocabulary; the old names stay as aliases.
RequiresOperator = DescriptorOperator
ProvidesOperator = DescriptorOperator


@strawberry.enum
class OptionKey(str, Enum):
    LABEL = "LABEL"
    DESCRIPTION = "DESCRIPTION"
    LOGO = "LOGO"
    VALUE = "VALUE"


@strawberry.enum(
    description="What a file an agent brings with it is: a 3D model (a binary glTF file), an image (PNG, JPEG or WebP), a CAD file to make a part from (STEP, STL or 3MF: downloaded, never drawn), or a frame (one self-contained HTML file a `<Frame>` runs sandboxed)."
)
class AssetKind(str, Enum):
    MODEL_3D = "MODEL_3D"
    IMAGE = "IMAGE"
    CAD = "CAD"
    FRAME = "FRAME"


@strawberry.enum(
    description="When a client shows an action's own blok: RUN for a run of the action (it reads the run as `task`), ASSIGN before one, to start it (no `task`; `<args />` places the argument form, `assign.start()` starts the run)."
)
class ActionBlokPhase(str, Enum):
    RUN = "RUN"
    ASSIGN = "ASSIGN"


@strawberry.enum(
    description="What draws a blok, as its `<Blok context=...>` says, and the renderer a catalog component lives in: PANEL (panels, dashboards, popouts), SCENE (a 3D view) or LOGO (an SVG drawing: an agent's logo, or an action's when the blok's kind is action)."
)
class ComponentContext(str, Enum):
    PANEL = "PANEL"
    SCENE = "SCENE"
    LOGO = "LOGO"


@strawberry.enum(
    description="Severity of a finding on a blok or a definition, as the blok vocabulary's diagnostic table levels it. An ERROR refuses a write, so only a blok rewritten by a migration (blok language v2) stores one; everything registered or written since stores WARNINGs."
)
class DiagnosticLevel(str, Enum):
    WARNING = "WARNING"
    ERROR = "ERROR"
