from django.db import migrations, models


class Migration(migrations.Migration):

    dependencies = [
        ('facade', '0043_things_and_profiles'),
    ]

    operations = [
        migrations.AddField(
            model_name='dependency',
            name='thing',
            field=models.JSONField(blank=True, help_text='A thing (kind THING) is depended on: its design {label, model, source}, shown when binding; never matched', null=True),
        ),
    ]
