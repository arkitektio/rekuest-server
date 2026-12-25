"""The leftover ``facade_occupancy`` table points at nothing any more.

0066 took it out of Django's models and kept it for the previous release's takt. Its foreign keys
stayed too, and Django, which no longer knows of them, neither clears a row nor cascades to it: a
user, task or slot such a row names could not be deleted, and no table could be flushed.
"""

from django.db import migrations

NO_FOREIGN_KEYS = """
DO $$
DECLARE one text;
BEGIN
  FOR one IN SELECT conname FROM pg_constraint
              WHERE conrelid = to_regclass('facade_occupancy') AND contype = 'f'
  LOOP
    EXECUTE format('ALTER TABLE facade_occupancy DROP CONSTRAINT %I', one);
  END LOOP;
END
$$;
"""


class Migration(migrations.Migration):
    dependencies = [
        ("facade", "0066_slots_by_person"),
    ]

    operations = [
        migrations.RunSQL(NO_FOREIGN_KEYS, migrations.RunSQL.noop),
    ]
