"""An action's hash is its contract, and what nothing used leaves the models.

The hash counts key, version, kind, statefulness and the shape of the ports, without empty
values. Agents that do not register again keep their rows, so every stored hash is computed
anew from its row: the same function as ``DefinitionInputModel.unique_hash``, on what is stored. A state definition's hash is over its ports as written, which no longer have
``effects``: they lose it, and are hashed again, so an agent registering finds its row.

The columns of the removed fields stay in the database (each has a default or is nullable), for
the previous release writes them; a later migration drops them.
"""

import hashlib
import json

from django.db import migrations


def filled(fields: dict) -> dict:
    return {key: value for key, value in fields.items() if value}


def shape(port: dict) -> dict:
    """What of a stored port the hash counts."""
    return filled(
        {
            **{
                key: port.get(key)
                for key in (
                    "key",
                    "kind",
                    "identifier",
                    "nullable",
                    "dimension",
                    "reference_unit",
                )
            },
            "choices": [choice["value"] for choice in port.get("choices") or []],
            "children": [shape(child) for child in port.get("children") or []],
            **{
                side: [
                    {key: item.get(key) for key in ("key", "operator", "value")}
                    for item in port.get(side) or []
                ]
                for side in ("requires", "provides")
            },
        }
    )


def contract_hash(action) -> str:
    identity = filled(
        {
            "key": action.key,
            "version": action.version,
            "kind": str(action.kind),
            "stateful": action.stateful,
            "args": [shape(port) for port in action.args or []],
            "returns": [shape(port) for port in action.returns or []],
        }
    )
    return hashlib.sha256(json.dumps(identity, sort_keys=True).encode()).hexdigest()


def rehash(apps, schema_editor) -> None:
    Action = apps.get_model("facade", "Action")
    fields = ("key", "version", "kind", "stateful", "args", "returns")
    for action in Action.objects.only(*fields).iterator():
        Action.objects.filter(pk=action.pk).update(hash=contract_hash(action))


def without_effects(ports: list[dict]) -> list[dict]:
    return [
        {
            key: without_effects(value) if key == "children" and value else value
            for key, value in port.items()
            if key != "effects"
        }
        for port in ports
    ]


def rehash_states(apps, schema_editor) -> None:
    StateDefinition = apps.get_model("facade", "StateDefinition")
    for definition in StateDefinition.objects.all():
        ports = without_effects(definition.ports or [])
        digest = hashlib.sha256(
            json.dumps({"ports": ports}, sort_keys=True).encode()
        ).hexdigest()
        same = StateDefinition.objects.filter(
            organization_id=definition.organization_id, hash=digest
        )
        # Two that differed only in how they said "no effects": the first keeps the hash.
        if not same.exists():
            StateDefinition.objects.filter(pk=definition.pk).update(
                hash=digest, ports=ports
            )


class Migration(migrations.Migration):
    dependencies = [
        ("facade", "0063_drawer_root_task"),
    ]

    operations = [
        migrations.RunPython(rehash, migrations.RunPython.noop),
        migrations.RunPython(rehash_states, migrations.RunPython.noop),
        migrations.SeparateDatabaseAndState(
            state_operations=[
                migrations.RemoveField(model_name="action", name="is_dev"),
                migrations.RemoveField(model_name="action", name="port_groups"),
                migrations.RemoveField(
                    model_name="dependency", name="prefered_instances"
                ),
                migrations.RemoveField(model_name="implementation", name="params"),
            ],
        ),
    ]
