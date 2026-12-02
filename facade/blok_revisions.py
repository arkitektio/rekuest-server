"""A custom blok's history: every write commits a ``BlokRevision`` and copies it onto the ``Blok``.

The ``Blok`` row and its ``BlokDependency`` rows stay what everything reads (search, demands,
takt, the UI); they are the head revision, projected. A write names the revision it started from
and is refused when another write landed in between, so an assistant that read a blok at the start
of a long turn never overwrites what a user (or another assistant) changed meanwhile. An undo is a
new revision with an old one's content: history only grows.
"""

from __future__ import annotations

import dataclasses
import hashlib
import json
import re
from collections.abc import Iterable
from typing import cast

from authentikate.models import User
from django.db import transaction
from django.db.models import Max

from facade import models
from facade.catalog_validation import dump_diagnostics, validate_blok_against_module
from facade.descriptors import compile_descriptors_to_jsonpath
from facade.json_types import JSONObject, json_object
from rekuest_core import enums as renums
from rekuest_core.inputs import models as rimodels
from rekuest_core.vocabulary import BlokScope, resolve_locals


class StaleRevisionError(ValueError):
    """The blok was changed after the revision a write started from."""

    def __init__(
        self,
        blok: models.Blok,
        base: models.BlokRevision | None,
        head: models.BlokRevision | None,
    ) -> None:
        self.head = head
        started = (
            "no revision" if base is None else f"revision {base.number} ({base.pk})"
        )
        now = "none" if head is None else f"revision {head.number} ({head.pk})"
        super().__init__(
            f"Blok '{blok.name}' changed since {started}: its head is {now}. Read it again and redo the change on top of it."
        )


@dataclasses.dataclass(frozen=True)
class BlokContent:
    """What a revision holds: everything that decides what a blok draws and which agents it needs
    (blok language v2). What the blok owns -- its locals, queries and subscriptions -- is in its
    tree (``<local>``, ``<query>``, ``<subscription>``)."""

    components: list[JSONObject]
    """The component tree as stored (one ``<Blok>`` root): a copy keeps it as it is, a check parses it."""
    context: renums.ComponentContext
    module: models.Module
    dependencies: list[rimodels.AgentDependencyInputModel]
    args: list[rimodels.ArgPortInputModel] = dataclasses.field(default_factory=list)
    """The items the blok is opened for, read under ``args.<key>``."""
    catalogs: list[str] = dataclasses.field(default_factory=list)
    demo: rimodels.BlokDemoInputModel | None = None
    vocab: int = 2

    def but(
        self,
        *,
        components: list[JSONObject] | None = None,
        module: models.Module | None = None,
        dependencies: list[rimodels.AgentDependencyInputModel] | None = None,
        args: list[rimodels.ArgPortInputModel] | None = None,
        catalogs: list[str] | None = None,
        demo: rimodels.BlokDemoInputModel | None = None,
    ) -> BlokContent:
        """This content with every part that is given replaced; ``None`` keeps a part. A new tree
        brings its context along (its ``<Blok>`` says it)."""
        context = self.context
        if components is not None and components:
            context = tree_context(components) or context
        return BlokContent(
            components=self.components if components is None else components,
            context=context,
            module=self.module if module is None else module,
            dependencies=self.dependencies if dependencies is None else dependencies,
            args=self.args if args is None else args,
            catalogs=self.catalogs if catalogs is None else catalogs,
            demo=self.demo if demo is None else demo,
        )

    def parsed_components(self) -> list[rimodels.ComponentNodeInputModel]:
        return [
            rimodels.ComponentNodeInputModel.model_validate(component)
            for component in self.components
        ]

    def stored_dependencies(self) -> list[dict]:
        return [dependency.model_dump(mode="json") for dependency in self.dependencies]

    def stored_args(self) -> list[dict]:
        return [arg.model_dump(mode="json") for arg in self.args]

    def stored_resolved_locals(self) -> list[dict]:
        """Every ``<local>`` of its tree as it resolves, by node: what is stored as ``resolved_locals``."""
        roots = self.parsed_components()
        if len(roots) != 1:
            return []
        resolved = resolve_locals(roots[0], tuple(self.dependencies))
        return [
            {"node": node, **each.local.model_dump(mode="json", exclude_none=True)}
            for node, each in resolved.items()
        ]

    def stored_demo(self) -> dict:
        return (
            self.demo.model_dump(mode="json", exclude_none=True)
            if self.demo is not None
            else {}
        )

    def rendering(self) -> dict[str, object]:
        """What decides what the blok draws: what :func:`blok_hash` hashes."""
        return rendering_of(
            self.components,
            self.context.value,
            self.vocab,
            self.catalogs,
            self.stored_demo(),
        )

    def hash(self) -> str:
        """sha256 of canonical JSON of every part; the module by its id. Parts that are empty are left out."""
        parts = {
            **self.rendering(),
            "module": self.module.pk,
            "dependencies": self.stored_dependencies(),
        }
        if self.args:
            parts["args"] = self.stored_args()
        canonical = json.dumps(
            parts, sort_keys=True, separators=(",", ":"), ensure_ascii=False
        )
        return hashlib.sha256(canonical.encode()).hexdigest()

    def scope(self, kinds: tuple[str, ...] = ("custom",)) -> BlokScope:
        """Where its tree is checked: mounted on its declared dependencies, as a custom blok."""
        return BlokScope(
            kinds=kinds,
            mount="a custom blok",
            dependencies=tuple(self.dependencies),
            args=tuple(arg.key for arg in self.args) if self.args else None,
            demo=self.demo,
        )

    def check_declarations(self) -> None:
        """What it says beside its tree well-formed; ``ValueError`` otherwise."""
        rimodels.check_blok_declarations(
            catalogs=self.catalogs,
            dependency_keys={dependency.key for dependency in self.dependencies},
            demo=self.demo,
        )
        rimodels.check_blok_args(self.context, self.args)

    def check(self) -> None:
        """What it says well-formed and its tree coherent with it (no catalog); ``ValueError`` otherwise."""
        self.check_declarations()
        if not self.components:
            # A custom blok created before it draws anything (createBlok without a tree): nothing to check yet.
            return
        scope = self.scope()
        rimodels.check_blok_manifest(
            self.parsed_components(),
            kinds=scope.kinds,
            mount=scope.mount,
            context=self.context,
            dependencies=self.dependencies,
            args=list(scope.args) if scope.args is not None else None,
            demo=self.demo,
        )


def tree_context(components: list[JSONObject]) -> renums.ComponentContext | None:
    """The context a stored tree's ``<Blok>`` says, or None when it says none readably."""
    from rekuest_core.vocabulary import BlokError, blok_header

    try:
        return renums.ComponentContext(
            blok_header(
                rimodels.ComponentNodeInputModel.model_validate(components[0])
            ).context
        )
    except (BlokError, ValueError):
        return None


SELF_KEY = "self"
"""The dependency an agent blok's own agent is: what a fork turns into a binding."""


def binding_key(identifier: str, taken: Iterable[str]) -> str:
    """The key a fork binds its app's agent under: the last segment of the app's identifier as a
    name (``live.arkitekt.gallery-app`` -> ``gallery_app``), numbered when the blok has it already."""
    name = (
        re.sub(
            r"_+", "_", re.sub(r"[^A-Za-z0-9_]", "_", identifier.rsplit(".", 1)[-1])
        ).strip("_")
        or "agent"
    )
    if name[0].isdigit():
        name = f"_{name}"
    used = {SELF_KEY, *taken}
    key, number = name, 2
    while key in used:
        key, number = f"{name}{number}", number + 1
    return key


def _unselfed_path(path: str, key: str) -> str:
    """A stored path of an agent blok as its fork holds it: ``self.x`` and ``deps.self.x`` read ``deps.<key>.x``."""
    parts = path.split(".")
    if parts[0] == SELF_KEY:
        return ".".join(("deps", key, *parts[1:]))
    if parts[:2] == ["deps", SELF_KEY]:
        return ".".join(("deps", key, *parts[2:]))
    return path


def _unselfed(value: object, key: str) -> object:
    """A stored tree (or a part of it) with every read and call of ``self`` on the binding ``key``."""
    if isinstance(value, list):
        return [_unselfed(item, key) for item in value]
    if not isinstance(value, dict):
        return value
    changed: dict[str, object] = {}
    for name, item in value.items():
        if name in ("path", "value_path") and isinstance(item, str):
            changed[name] = _unselfed_path(item, key)
        elif name == "dependency" and item == SELF_KEY and "operation" in value:
            changed[name] = key
        else:
            changed[name] = _unselfed(item, key)
    if value.get("component") in ("local", "dependencies"):
        # `like` is a literal: `self.<action>[.<arg>]` names the app's own action.
        changed["props"] = [
            {**prop, "static_value": _unselfed_path(prop["static_value"], key)}
            if isinstance(prop, dict)
            and prop.get("key") == "like"
            and isinstance(prop.get("static_value"), str)
            else prop
            for prop in cast("list[object]", changed.get("props") or [])
        ]
    return changed


def as_custom(content: BlokContent, key: str) -> BlokContent:
    """What a fork of a provided blok holds: a custom blok, its app's own agent (``self``) one
    it is bound to as ``key`` (written ``agents.<key>``, stored ``deps.<key>``). Nothing else of
    the tree changes: the dependencies it declares for an action stay the viewer's to pick."""
    components = [
        json_object(cast("dict[str, object]", _unselfed(component, key)))
        for component in content.components
    ]
    if components:
        root: dict[str, object] = dict(components[0])
        root["props"] = [
            {**prop, "static_value": "custom"} if prop.get("key") == "kind" else prop
            for prop in cast("list[dict[str, object]]", root.get("props") or [])
        ]
        components = [json_object(root), *components[1:]]
    dependencies = [
        dependency.model_copy(update={"key": key})
        if dependency.key == SELF_KEY
        else dependency
        for dependency in content.dependencies
    ]
    demo = content.demo
    if demo is not None and isinstance(demo.deps, dict) and SELF_KEY in demo.deps:
        demo = demo.model_copy(
            update={
                "deps": {
                    (key if name == SELF_KEY else name): value
                    for name, value in demo.deps.items()
                }
            }
        )
    return content.but(components=components, dependencies=dependencies, demo=demo)


REMIX_GRID_MIN_COLUMN = "22rem"
"""How narrow a remix's grid lets a cell get before it wraps onto a new row."""


def _prefixed(value: object, prefix: str) -> object:
    """A stored tree (or a part of it) with every node id under ``prefix``: one id space per source."""
    if isinstance(value, list):
        return [_prefixed(item, prefix) for item in value]
    if not isinstance(value, dict):
        return value
    changed = {name: _prefixed(item, prefix) for name, item in value.items()}
    if isinstance(value.get("id"), str) and "component" in value:
        changed["id"] = f"{prefix}{value['id']}"
    return changed


def remix_contents(
    sources: list[tuple[BlokContent, str]],
) -> tuple[BlokContent, list[str]]:
    """One custom blok drawing every source agent blok side by side.

    ``sources`` pairs each agent blok's content with the name its app is known by (its app's
    identifier). Each source's own agent (``self``) becomes a binding of its own
    (:func:`binding_key`, numbered when two come from one app); what a source declares on its
    ``<Blok>`` (locals, queries, subscriptions, ...) moves to the front of the remix's ``<Blok>``,
    the first ``<logo>`` only; the rest of a panel goes into one cell of a ``<Grid>``, one cell per
    source, while a scene's are drawn together in the one scene. A clash (two sources declaring
    one name, or the same dependency key differently) is left to :meth:`BlokContent.check`.
    Returns the remix and, per source, the key its own agent is bound under."""
    from rekuest_core.vocabulary.declared import DECLARATION_COMPONENTS, LOGO_COMPONENT

    if not sources:
        raise ValueError("Name at least one agent blok to remix.")
    first = sources[0][0]
    context = first.context
    if context == renums.ComponentContext.LOGO:
        raise ValueError(
            "A logo draws its agent or action: it is not remixed, only panels and scenes are."
        )
    for content, _ in sources:
        if content.context != context:
            raise ValueError(
                f"A {context.value.lower()} and a {content.context.value.lower()} are not remixed into one blok: pick bloks that are all panels, or all scenes."
            )
        if content.module.pk != first.module.pk:
            raise ValueError(
                f"These bloks are drawn by different UIs ('{first.module.name}' and '{content.module.name}'), so they are not remixed into one."
            )
        if content.args:
            raise ValueError(
                "A blok that is opened for an item (it takes args) is not remixed."
            )

    taken: list[str] = []
    dependencies: dict[str, rimodels.AgentDependencyInputModel] = {}
    demo_deps: dict[str, object] = {}
    catalogs: list[str] = []
    declarations: list[object] = []
    bodies: list[list[object]] = []
    has_logo = False
    root_props: list[object] = []
    for index, (content, identifier) in enumerate(sources):
        own = {dependency.key for dependency in content.dependencies}
        key = binding_key(identifier, [*taken, *(own - {SELF_KEY})])
        custom = as_custom(content, key)
        taken.append(key)
        for dependency in custom.dependencies:
            known = dependencies.get(dependency.key)
            if known is not None and known != dependency:
                raise ValueError(
                    f"Two of these bloks need an agent under the same name, '{dependency.key}', for different things, so they are not remixed into one."
                )
            dependencies[dependency.key] = dependency
        if custom.demo is not None and isinstance(custom.demo.deps, dict):
            demo_deps.update(custom.demo.deps)
        catalogs.extend(c for c in custom.catalogs if c not in catalogs)
        if not custom.components:
            continue
        root = cast(
            "dict[str, object]", _prefixed(custom.components[0], f"remix{index}:")
        )
        if not root_props:
            root_props = list(cast("list[object]", root.get("props") or []))
        body: list[object] = []
        for child in cast("list[object]", root.get("children") or []):
            component = child.get("component") if isinstance(child, dict) else None
            if component == LOGO_COMPONENT:
                if not has_logo:
                    declarations.append(child)
                    has_logo = True
            elif component in DECLARATION_COMPONENTS:
                declarations.append(child)
            else:
                body.append(child)
        bodies.append(body)

    if context == renums.ComponentContext.PANEL and len(bodies) > 1:
        cells = [
            {
                "id": f"Blok[0]/Grid[0]/Column[{index}]",
                "component": "Column",
                "props": [{"key": "gap", "static_value": "1rem"}],
                "children": body,
            }
            for index, body in enumerate(bodies)
        ]
        drawn: list[object] = [
            {
                "id": "Blok[0]/Grid[0]",
                "component": "Grid",
                "props": [
                    {"key": "minColumnWidth", "static_value": REMIX_GRID_MIN_COLUMN},
                    {"key": "gap", "static_value": "1rem"},
                ],
                "children": cells,
            }
        ]
    else:
        drawn = [child for body in bodies for child in body]

    root = {
        "id": "Blok[0]",
        "component": "Blok",
        "props": root_props
        or [
            {"key": "kind", "static_value": "custom"},
            {"key": "context", "static_value": context.value.lower()},
        ],
        "children": [*declarations, *drawn],
    }
    demo = (
        rimodels.BlokDemoInputModel(deps=cast("object", demo_deps))
        if demo_deps
        else None
    )
    remix = BlokContent(
        components=[json_object(cast("dict[str, object]", root))],
        context=context,
        module=first.module,
        dependencies=list(dependencies.values()),
        catalogs=catalogs,
        demo=demo,
        vocab=first.vocab,
    )
    return remix, taken


def rendering_of(
    components: object,
    context: str,
    vocab: int,
    catalogs: list[str],
    demo: dict,
) -> dict[str, object]:
    """A blok's rendering parts as hashed: the tree (its declarations included), the context and
    the language version always, the rest only when set."""
    parts: dict[str, object] = {
        "components": components,
        "context": context,
        "vocab": vocab,
    }
    optional: dict[str, object] = {"catalogs": catalogs, "demo": demo}
    parts.update(
        {key: value for key, value in optional.items() if value not in (None, [], {})}
    )
    return parts


def dependency_input_of(
    row: models.BlokDependency,
) -> rimodels.AgentDependencyInputModel:
    """A dependency row as the input that declares it."""
    return rimodels.AgentDependencyInputModel(
        key=row.key,
        app=row.app_filter,
        version=row.version_filter,
        description=row.description,
        optional=row.optional,
        action_dependencies=row.get_action_dependencies(),
        state_dependencies=row.get_state_dependencies(),
        auto_resolvable=row.auto_resolvable,
        min_viable_instances=row.min_viable_instances,
        max_viable_instances=row.max_viable_instances,
    )


def content_of_blok(blok: models.Blok) -> BlokContent:
    """What a blok holds now, read off its row and its dependency rows."""
    return BlokContent(
        components=[json_object(component) for component in blok.components],
        context=renums.ComponentContext(blok.context),
        module=blok.module,
        dependencies=[
            dependency_input_of(row) for row in blok.dependencies.order_by("key")
        ],
        args=[rimodels.ArgPortInputModel(**arg) for arg in blok.args or []],
        catalogs=list(blok.catalogs or []),
        demo=rimodels.BlokDemoInputModel(**blok.demo) if blok.demo else None,
    )


def content_of_revision(revision: models.BlokRevision) -> BlokContent:
    return BlokContent(
        components=[json_object(component) for component in revision.components],
        context=renums.ComponentContext(revision.context),
        module=revision.module,
        dependencies=[
            rimodels.AgentDependencyInputModel(**dependency)
            for dependency in revision.dependencies
        ],
        args=[rimodels.ArgPortInputModel(**arg) for arg in revision.args or []],
        catalogs=list(revision.catalogs or []),
        demo=rimodels.BlokDemoInputModel(**revision.demo) if revision.demo else None,
    )


def sync_blok_dependencies(
    blok: models.Blok, dependencies: Iterable[rimodels.AgentDependencyInputModel]
) -> None:
    """Upsert ``BlokDependency`` rows by ``(blok, key)`` and delete every key not declared any more.

    Upserting keeps a kept key's row, so the agent mappings that point at it stay bound. A
    ``BlokAgentMapping`` of a deleted key keeps its row with ``dependency=NULL`` (``SET_NULL``).
    """
    existing = {dep.key: dep for dep in blok.dependencies.all()}
    for declared in dependencies:
        dependency, _ = models.BlokDependency.objects.update_or_create(
            blok=blok,
            key=declared.key,
            defaults=dict(
                action_demands=[
                    d.model_dump() for d in declared.action_dependencies or []
                ],
                state_demands=[
                    d.model_dump() for d in declared.state_dependencies or []
                ],
                app_filter=declared.app,
                version_filter=declared.version,
                optional=declared.optional,
                description=declared.description,
                auto_resolvable=declared.auto_resolvable,
                min_viable_instances=declared.min_viable_instances,
                max_viable_instances=declared.max_viable_instances,
            ),
        )
        existing.pop(declared.key, None)
        # A key declared again (an undo of its removal) takes back the bindings that lost it.
        models.BlokAgentMapping.objects.filter(
            materialized_blok__blok=blok, key=declared.key, dependency__isnull=True
        ).update(dependency=dependency)
    for stale in existing.values():
        stale.delete()


def sync_blok_arg_ports(
    blok: models.Blok, args: Iterable[rimodels.ArgPortInputModel]
) -> None:
    """Replace the blok's ``BlokArgPort`` rows with ``args``' port trees, parents before children.

    The rows are what ``demands`` match; ``key_path`` is dotted from the root, ``requires``
    compiled to the JSONPath an item's descriptors are tested with, as takt writes them."""

    def row(
        port: rimodels.ArgPortInputModel,
        parent: models.BlokArgPort | None,
        index: int,
        parent_path: str,
    ) -> tuple[rimodels.ArgPortInputModel, str, models.BlokArgPort]:
        path = f"{parent_path}.{port.key}" if parent_path else port.key
        return (
            port,
            path,
            models.BlokArgPort(
                blok=blok,
                parent=parent,
                index=index,
                key=port.key,
                key_path=path,
                kind=getattr(port.kind, "value", port.kind),
                identifier=port.identifier,
                compiled_jsonpath=compile_descriptors_to_jsonpath(port.requires or []),
                nullable=port.nullable,
                dimension=port.dimension,
            ),
        )

    blok.arg_ports.all().delete()
    level = [row(port, None, index, "") for index, port in enumerate(args)]
    while level:
        models.BlokArgPort.objects.bulk_create([port_row for _, _, port_row in level])
        level = [
            row(child, port_row, index, path)
            for port, path, port_row in level
            for index, child in enumerate(port.children or [])
        ]


def _diagnostics(content: BlokContent) -> list[dict]:
    """The warnings on ``content`` against its module, as a blok row stores them; an error refuses it."""
    if not content.components:
        return []
    return dump_diagnostics(
        validate_blok_against_module(
            content.module, content.parsed_components(), content.scope()
        )
    )


def lock_blok(blok_id: int) -> models.Blok:
    """The blok row, locked until the transaction ends: writes to one blok queue behind each other."""
    return (
        models.Blok.objects.select_for_update(of=("self",))
        .select_related("head", "module")
        .get(pk=blok_id)
    )


@transaction.atomic
def commit_revision(
    blok: models.Blok,
    content: BlokContent,
    *,
    base: models.BlokRevision | None,
    guarded: bool = True,
    author: User | None,
    task: models.Task | None = None,
    message: str | None = None,
) -> models.BlokRevision:
    """Commit ``content`` as the custom blok's next revision and copy it onto the blok, its
    tree's locals as they resolve stored beside it.

    Joins the caller's transaction, if any. With ``guarded`` the write is refused
    (:class:`StaleRevisionError`) unless ``base`` is still the head; an unguarded write (the
    old ``updateBlok`` / ``createBlok``) lands on whatever the head is. Content equal to the
    head's commits nothing and returns the head.
    """
    if blok.app_id is not None:
        raise ValueError(
            f"Blok '{blok.name}' is provided by its agents and has no revisions; fork it to edit it."
        )
    locked = lock_blok(blok.pk)
    head = locked.head
    if guarded and (None if base is None else base.pk) != (
        None if head is None else head.pk
    ):
        raise StaleRevisionError(locked, base, head)

    content_hash = content.hash()
    if head is not None and head.content_hash == content_hash:
        # Nothing to commit, but the findings and the resolved locals depend on the module as it is now.
        locked.diagnostics = _diagnostics(content)
        locked.resolved_locals = content.stored_resolved_locals()
        locked.save(update_fields=["diagnostics", "resolved_locals"])
        blok.refresh_from_db()
        return head

    number = (locked.revisions.aggregate(last=Max("number"))["last"] or 0) + 1
    revision = models.BlokRevision.objects.create(
        blok=locked,
        number=number,
        parent=head,
        components=content.components,
        context=content.context.value,
        module=content.module,
        dependencies=content.stored_dependencies(),
        args=content.stored_args(),
        vocab=content.vocab,
        catalogs=content.catalogs,
        resolved_locals=content.stored_resolved_locals(),
        demo=content.stored_demo(),
        content_hash=content_hash,
        author=author,
        task=task,
        message=message,
    )

    locked.components = revision.components
    locked.context = revision.context
    locked.module = content.module
    locked.diagnostics = _diagnostics(content)
    locked.head = revision
    # The rows are rewritten only when the args change: a fork copied its provided blok's already.
    args_changed = locked.args != revision.args
    locked.args = revision.args
    locked.vocab = revision.vocab
    locked.catalogs = revision.catalogs
    locked.resolved_locals = revision.resolved_locals
    locked.demo = revision.demo
    locked.save(
        update_fields=[
            "components",
            "context",
            "module",
            "args",
            "vocab",
            "catalogs",
            "resolved_locals",
            "demo",
            "diagnostics",
            "head",
        ]
    )
    sync_blok_dependencies(locked, content.dependencies)
    if args_changed:
        sync_blok_arg_ports(locked, content.args)

    # The caller's instance reads what was written.
    blok.refresh_from_db()
    return revision
