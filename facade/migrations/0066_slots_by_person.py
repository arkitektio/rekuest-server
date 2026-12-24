"""Schedules and triggers keep who a person chose; labels no longer fill a slot.

What a workflow names in a place (a slot's owner, a thing, a route's mover) is one agent that a
person picks: the rows registered before that are brought in line.

The ``facade_occupancy`` table stays in the database, emptied, for the previous release's takt
still names it; a later migration drops it.
"""

from django.db import migrations, models

# As 0051 made it, without the labels.
DROP_EMPTY_DYNAMIC_SLOT = """
CREATE OR REPLACE FUNCTION facade_drop_empty_dynamic_slot() RETURNS trigger AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    DELETE FROM facade_placement WHERE space_id = OLD.space_id AND on_id = OLD.agent_id;
  END IF;
  IF OLD.slot_id IS NOT NULL AND (TG_OP = 'DELETE' OR NEW.slot_id IS DISTINCT FROM OLD.slot_id) THEN
    DELETE FROM facade_slot s
     WHERE s.id = OLD.slot_id
       AND s.dynamic
       AND NOT EXISTS (SELECT 1 FROM facade_placement p WHERE p.slot_id = s.id OR p.moving_to_id = s.id)
       AND NOT EXISTS (SELECT 1 FROM facade_taughtroute r WHERE r.from_slot_id = s.id OR r.to_slot_id = s.id);
  END IF;
  RETURN NULL;
END
$$ LANGUAGE plpgsql;
"""

# takt's `places_name`, over what is registered.
ONE_BY_PERSON = """
UPDATE facade_dependency d
   SET auto_resolvable = false, max_viable_instances = 1,
       min_viable_instances = LEAST(d.min_viable_instances, 1)
  FROM facade_implementation i
 WHERE i.id = d.implementation_id
   AND (jsonb_typeof(d.slots) = 'array' OR jsonb_typeof(d.thing) = 'object'
     OR EXISTS (SELECT 1 FROM jsonb_path_query(COALESCE(i.routes, '[]'), '$[*]') r
                 WHERE d.key IN (r ->> 'mover', split_part(r ->> 'source', '.', 1),
                                 split_part(r ->> 'target', '.', 1)))
     OR EXISTS (SELECT 1 FROM jsonb_path_query(COALESCE(i.place_requires, '[]'), '$[*]') p
                 WHERE d.key IN (p ->> 'thing', p ->> 'owner')));
"""

NO_LABELS = """
UPDATE facade_implementation
   SET place_requires = NULLIF(jsonb_path_query_array(place_requires, '$[*] ? (@.kind != "FILLED")'), '[]')
 WHERE place_requires @> '[{"kind": "FILLED"}]';
DELETE FROM facade_occupancy;
"""

CHOSEN = "Who a person chose for the dependencies of its target, as an assign carries them: [{key, mapped_agents: [{key, agent, ...}], auto_resolve}]"


class Migration(migrations.Migration):
    dependencies = [
        ("facade", "0065_ephemeral_calls"),
    ]

    operations = [
        migrations.AddField(
            model_name="schedule",
            name="dependencies",
            field=models.JSONField(
                blank=True, db_default=[], default=list, help_text=CHOSEN
            ),
        ),
        migrations.AddField(
            model_name="trigger",
            name="dependencies",
            field=models.JSONField(
                blank=True, db_default=[], default=list, help_text=CHOSEN
            ),
        ),
        migrations.RunSQL(
            [DROP_EMPTY_DYNAMIC_SLOT, ONE_BY_PERSON, NO_LABELS],
            migrations.RunSQL.noop,
        ),
        migrations.AlterField(
            model_name="implementation",
            name="place_requires",
            field=models.JSONField(
                blank=True,
                help_text="Where its things must be before it runs (RFC-2): [{kind: AT, thing, owner, slot}], owner a dependency key or 'self'. Unmet holds it",
                null=True,
            ),
        ),
        migrations.SeparateDatabaseAndState(
            state_operations=[migrations.DeleteModel(name="Occupancy")],
        ),
    ]
