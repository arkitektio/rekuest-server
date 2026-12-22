from django.db import migrations, models


class Migration(migrations.Migration):

    dependencies = [
        ("facade", "0062_lock_request_defaults"),
    ]

    operations = [
        migrations.AddField(
            model_name="memorydrawer",
            name="root_task",
            field=models.BigIntegerField(blank=True, db_index=True, help_text="The id of the root task it was shelved under: when that ends, takt has the agent drop it. NULL for one shelved outside a task or over GraphQL. Not a foreign key: takt deletes tasks with SQL of its own.", null=True),
        ),
    ]
