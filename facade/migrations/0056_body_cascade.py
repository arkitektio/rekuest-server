from django.db import migrations

_RULES = """
DO $$
DECLARE name text;
BEGIN
    FOR name IN SELECT conname FROM pg_constraint
                 WHERE conrelid = 'facade_body'::regclass AND contype = 'f'
    LOOP
        EXECUTE format('ALTER TABLE facade_body DROP CONSTRAINT %I', name);
    END LOOP;
    ALTER TABLE facade_body ADD CONSTRAINT facade_body_agent_id_cascade
        FOREIGN KEY (agent_id) REFERENCES facade_agent (id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED;
    ALTER TABLE facade_body ADD CONSTRAINT facade_body_task_id_null
        FOREIGN KEY (task_id) REFERENCES facade_task (id) ON DELETE SET NULL DEFERRABLE INITIALLY DEFERRED;
END $$;
"""


class Migration(migrations.Migration):
    """A body goes with its agent and outlives its task: takt deletes both in SQL."""

    dependencies = [
        ("facade", "0055_movable_agents"),
    ]

    operations = [
        migrations.RunSQL(_RULES, migrations.RunSQL.noop),
    ]
