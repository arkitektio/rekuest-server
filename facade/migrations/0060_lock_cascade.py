from django.db import migrations

_RULES = """
DO $$
DECLARE name text;
BEGIN
    SELECT conname INTO name FROM pg_constraint
     WHERE conrelid = 'facade_lockrequest'::regclass AND contype = 'f'
       AND confrelid = 'facade_task'::regclass;
    EXECUTE format('ALTER TABLE facade_lockrequest DROP CONSTRAINT %I', name);
    ALTER TABLE facade_lockrequest ADD CONSTRAINT facade_lockrequest_task_id_cascade
        FOREIGN KEY (task_id) REFERENCES facade_task (id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED;
    SELECT conname INTO name FROM pg_constraint
     WHERE conrelid = 'facade_lock'::regclass AND contype = 'f'
       AND confrelid = 'facade_lockrequest'::regclass;
    EXECUTE format('ALTER TABLE facade_lock DROP CONSTRAINT %I', name);
    ALTER TABLE facade_lock ADD CONSTRAINT facade_lock_request_id_null
        FOREIGN KEY (request_id) REFERENCES facade_lockrequest (id) ON DELETE SET NULL DEFERRABLE INITIALLY DEFERRED;
END $$;
"""


class Migration(migrations.Migration):
    """A lock request goes with its task, and frees what it held: takt deletes both in SQL."""

    dependencies = [
        ("facade", "0059_locks"),
    ]

    operations = [
        migrations.RunSQL(_RULES, migrations.RunSQL.noop),
    ]
