from django.db import migrations

_CASCADE = """
DO $$
DECLARE name text;
BEGIN
    SELECT c.conname INTO name
      FROM pg_constraint c
      JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = ANY (c.conkey)
     WHERE c.conrelid = 'facade_booking'::regclass AND c.contype = 'f' AND a.attname = 'task_id';
    EXECUTE format('ALTER TABLE facade_booking DROP CONSTRAINT %I', name);
    ALTER TABLE facade_booking ADD CONSTRAINT facade_booking_task_id_cascade
        FOREIGN KEY (task_id) REFERENCES facade_task (id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED;
END $$;
"""


class Migration(migrations.Migration):
    """A booking's task key cascades: takt deletes tasks in SQL. Apart from 0038, which creates the
    table: Django adds a new table's foreign keys only at the end of its migration."""

    dependencies = [
        ("facade", "0038_bookings"),
    ]

    operations = [
        migrations.RunSQL(_CASCADE, migrations.RunSQL.noop),
    ]
