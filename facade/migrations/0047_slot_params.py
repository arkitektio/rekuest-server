from django.db import migrations, models


class Migration(migrations.Migration):

    dependencies = [
        ('facade', '0046_taught_routes'),
    ]

    operations = [
        migrations.AddField(
            model_name='implementation',
            name='slot_params',
            field=models.JSONField(blank=True, help_text="Slots a person picks when assigning it (RFC-2): [{key, accepts?, extent?}]. A workflow's `Slot` parameters", null=True),
        ),
        migrations.AddField(
            model_name='task',
            name='slot_bindings',
            field=models.JSONField(blank=True, help_text="The slots picked for its implementation's slot params (RFC-2): {key: slot id}", null=True),
        ),
        migrations.AlterField(
            model_name='implementation',
            name='routes',
            field=models.JSONField(blank=True, help_text="The routes it moves things along (RFC-2): [{key, mover, source, target, multi}], over its dependency keys ('opentrons.sample', 'opentrons.rack[*]') and slot params ('bench'). Bound when used; shown as a forecast", null=True),
        ),
    ]
