from django.db import migrations

_CASCADE = """
DO $$
DECLARE name text;
BEGIN
    SELECT c.conname INTO name
      FROM pg_constraint c
      JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = ANY (c.conkey)
     WHERE c.conrelid = 'facade_liveblok'::regclass AND c.contype = 'f' AND a.attname = '{column}';
    EXECUTE format('ALTER TABLE facade_liveblok DROP CONSTRAINT %I', name);
    ALTER TABLE facade_liveblok ADD CONSTRAINT facade_liveblok_{column}_cascade
        FOREIGN KEY ({column}) REFERENCES {parent} (id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED;
END $$;
"""


class Migration(migrations.Migration):
    """A live blok goes with its task and its materialization: takt deletes both in SQL. Apart from
    0072, which creates the table: Django adds a new table's foreign keys only at the end of its migration."""

    dependencies = [
        ("facade", "0072_live_blok"),
    ]

    operations = [
        migrations.RunSQL(
            _CASCADE.format(column=column, parent=parent), migrations.RunSQL.noop
        )
        for column, parent in (
            ("task_id", "facade_task"),
            ("materialized_blok_id", "facade_materializedblok"),
        )
    ]
