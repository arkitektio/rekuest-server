from django.db import migrations

_SET_NULL = """
DO $$
DECLARE name text;
BEGIN
    SELECT conname INTO name FROM pg_constraint
     WHERE conrelid = 'facade_scriptrevision'::regclass AND contype = 'f'
       AND confrelid = 'facade_task'::regclass;
    EXECUTE format('ALTER TABLE facade_scriptrevision DROP CONSTRAINT %I', name);
    ALTER TABLE facade_scriptrevision ADD CONSTRAINT facade_scriptrevision_task_id_null
        FOREIGN KEY (task_id) REFERENCES facade_task (id) ON DELETE SET NULL DEFERRABLE INITIALLY DEFERRED;
END $$;
"""


class Migration(migrations.Migration):
    """A script revision lets go of its task: takt deletes tasks in SQL."""

    dependencies = [
        ("facade", "0068_script"),
    ]

    operations = [
        migrations.RunSQL(_SET_NULL, migrations.RunSQL.noop),
    ]
