from enum import Enum

import strawberry
from django.db.models import TextChoices


class TaskEventChoices(TextChoices):
    """These are the possible events that can happen to a Task.

    The events are ordered by their appearance in the lifecycle of a Task.


    """

    QUEUED = "QUEUED", "Queued (Task was queued)"
    BOUND = "BOUND", "Bound (Task was bound to an Agent)"
    STARTED = "STARTED", "Started (Agent accepted and began the Task)"
    UNASSIGN = "UNASSIGN", "Unassign (Agent received the Task)"
    PROGRESS = "PROGRESS", "Progress (Agent is making progress on the Task)"
    CANCELLING = (
        "CANCELLING",
        "Cancelling (a cancel was requested; awaiting the agent's confirmation)",
    )
    CANCELLED = "CANCELLED", "Cancelled (the agent cancelled the task)"
    INTERRUPTING = (
        "INTERRUPTING",
        "Interrupting (an interrupt was requested; awaiting the agent's confirmation)",
    )
    INTERRUPTED = "INTERRUPTED", "Interrupted (the agent interrupted the task)"
    PAUSING = (
        "PAUSING",
        "Pausing (a pause was requested; awaiting the agent's confirmation)",
    )
    PAUSED = "PAUSED", "Paused (the agent suspended the task)"
    RESUMING = (
        "RESUMING",
        "Resuming (a resume was requested; awaiting the agent's confirmation)",
    )
    RESUMED = "RESUMED", "Resumed (the agent resumed the task)"
    HELD = (
        "HELD",
        "Held (waits for a person to approve it: a child an agent asked for, or the task's own hold)",
    )
    DECIDED = "DECIDED", "Decided (a person, or auto-mode, answered a hold)"
    DENIED = (
        "DENIED",
        "Denied (a person refused to let a held child run; it never started)",
    )
    DELEGATE = "DELEGATE", "Delegate (Task was delegated to another Task)"
    FAILED = "FAILED"
    CRITICAL = "CRITICAL"
    LOST = "LOST", "Lost (its agent died while it ran; its fate is unknown)"
    LATE_REPORT = (
        "LATE_REPORT",
        "Late report (the agent reported an outcome after the task was lost)",
    )

    YIELD = (
        "YIELD",
        "Yields (Agent yielded the result)",
    )  # One yield can be interpreted as a return
    COMPLETED = "COMPLETED", "Completed (Agent finished the Task)"
    LOG = "LOG", "Log (Agent logged a message)"
    EFFECT = (
        "EFFECT",
        "Effect (the task took a value from outside itself: the clock, randomness, a sleep deadline)",
    )
    INFORM = "INFORM", "Inform (the task showed a person a blok while it carried on)"


class TaskInstructChoices(TextChoices):
    """These are the possible events that are instructed to a Task."""

    ASSIGN = "ASSIGN", "Assign (Agent accepted the Task)"
    CANCEL = "CANCEL", "Unassign (Agent received the Task)"
    RESUME = "RESUME", "Resume (Agent resumed the Task)"
    PAUSE = "PAUSE", "Pause (Agent paused the Task)"
    INTERRUPT = "INTERRUPT", "Interrupt (Agent interupted the Task)"
    COLLECT = "COLLECT", "Collect instruction received"


@strawberry.enum(description="The event kind of the taskevent")
class TaskInstructKind(str, Enum):
    """These are the possible events that are instructed to a Task."""

    ASSIGN = "ASSIGN"
    CANCEL = "CANCEL"
    RESUME = "RESUME"
    PAUSE = "PAUSE"
    INTERRUPT = "INTERRUPT"
    COLLECT = "COLLECT"


@strawberry.enum(description="The event kind of the taskevent")
class TaskEventKind(str, Enum):
    """These are the possible events that can happen to a Task.

    The events are ordered by their appearance in the lifecycle of a Task.
    """

    BOUND = "BOUND"
    QUEUED = "QUEUED"
    STARTED = "STARTED"
    PROGRESS = "PROGRESS"
    DELEGATE = "DELEGATE"
    # Mirrors TaskEventChoices.UNASSIGN. Without it, coercing a persisted UNASSIGN row in the
    # task subscriptions raises ValueError.
    UNASSIGN = "UNASSIGN"

    YIELD = "YIELD"
    COMPLETED = "COMPLETED"

    # Log Events
    LOG = "LOG"
    # A value the task took from outside itself, recorded for replay
    EFFECT = "EFFECT"
    CANCELLING = "CANCELLING"
    CANCELLED = "CANCELLED"
    INTERRUPTING = "INTERRUPTING"
    INTERRUPTED = "INTERRUPTED"
    PAUSING = "PAUSING"
    PAUSED = "PAUSED"
    RESUMING = "RESUMING"
    RESUMED = "RESUMED"
    # Waits for a person's decision: a child an agent asked for (never dispatched until
    # approved), or the task's own hold.
    HELD = "HELD"
    # A hold was answered: by a person, or by auto-mode.
    DECIDED = "DECIDED"
    # The task showed a person a blok and carried on.
    INFORM = "INFORM"
    # A person refused a held child: it ended without ever running.
    DENIED = "DENIED"
    FAILED = "FAILED"
    CRITICAL = "CRITICAL"
    # Its agent died while it ran: not failed, fate unknown. Whoever called decides.
    LOST = "LOST"
    # What the agent reported after the task was lost: kept, but it does not replace LOST.
    LATE_REPORT = "LATE_REPORT"


class TaskPolicyChoices(TextChoices):
    """Whether the children an agent asks for wait for a person (persisted on ``Task.policy``)."""

    ASK = "ASK", "Ask (an agent's child waits until a person approves it)"
    AUTO = (
        "AUTO",
        "Auto (an agent's children run, and its own holds are approved, without asking)",
    )


@strawberry.enum(
    description="Whether the work an agent asks for waits for a person. ASK: a child an agent assigns is held until a person approves it, and the task's own holds wait for a decision. AUTO: they are approved without asking (auto-mode). Set on a root assign; every child inherits its parent's."
)
class TaskPolicy(str, Enum):
    ASK = "ASK"
    AUTO = "AUTO"


class TaskTriggerReactionChoices(TextChoices):
    """What a task trigger does to its task (persisted on ``TaskTrigger.reaction``)."""

    HOLD = "HOLD", "Hold (a scheduled task waits for a person's decision)"
    REASSIGN_IF_POSSIBLE = (
        "REASSIGN_IF_POSSIBLE",
        "Reassign if possible (a scheduled task goes to another available agent)",
    )
    CANCEL = "CANCEL", "Cancel"
    INTERRUPT = "INTERRUPT", "Interrupt (a running task)"
    PAUSE = "PAUSE", "Pause (a running task)"


@strawberry.enum(
    description="What a task trigger does to its own task. HOLD: a scheduled task waits for a person's decision. REASSIGN_IF_POSSIBLE: a scheduled task goes to another available agent of its action. CANCEL: the task is cancelled. INTERRUPT, PAUSE: a running task is interrupted or paused. A reaction that does not fit the task's state is skipped, and said so in its log."
)
class TaskTriggerReaction(str, Enum):
    HOLD = "HOLD"
    REASSIGN_IF_POSSIBLE = "REASSIGN_IF_POSSIBLE"
    CANCEL = "CANCEL"
    INTERRUPT = "INTERRUPT"
    PAUSE = "PAUSE"


@strawberry.enum(
    description="What an assign does when what it books is taken. NOW_ONLY: refuse a task that should run now. ALLOW_SCHEDULE: schedule it at the first time everything it books is free. A task scheduled for later is never refused for a clash."
)
class SchedulePolicy(str, Enum):
    NOW_ONLY = "NOW_ONLY"
    ALLOW_SCHEDULE = "ALLOW_SCHEDULE"


@strawberry.enum(
    description="What an assign asks for should its task's agent be lost while it runs. FAIL: it ends LOST. RESUME: a workflow is sent again with what it recorded and goes on (refused for anything else). RESTART: it is run again from the start (refused for a workflow). Whether a repeat is fine is the caller's judgement. Not set, a workflow resumes and anything else ends LOST."
)
class OnLost(str, Enum):
    FAIL = "FAIL"
    RESUME = "RESUME"
    RESTART = "RESTART"


@strawberry.enum(
    description="What an agent says of a task it is asked about, from memory and at once. UNKNOWN: it has no such task (from the agent the task was given to, that ends the task LOST). WAITING: taken, not started yet. RUNNING: started, and at work. PAUSED: stopped at a pause point until it is resumed. HELD: waiting for a person's decision. ENDED: its end was reported. Not a column of a task: nothing sorts or filters by it."
)
class TaskStatus(str, Enum):
    UNKNOWN = "UNKNOWN"
    WAITING = "WAITING"
    RUNNING = "RUNNING"
    PAUSED = "PAUSED"
    HELD = "HELD"
    ENDED = "ENDED"


@strawberry.enum(
    description="What an approval is remembered as: the allowance it leaves on the user's auto list. RUN: this action, whoever asks, for the rest of this run. ASKER: this action whenever the action that asked now asks again, in every run of the user. ALWAYS: this action, whoever asks, in every run of the user."
)
class HoldRemember(str, Enum):
    RUN = "RUN"
    ASKER = "ASKER"
    ALWAYS = "ALWAYS"


@strawberry.enum(
    description="Where the thing of a move that failed halfway is now, and so how the move goes on. THERE: you put it in the target, the move is done and the run goes on. AGAIN: you put it back where it came from, its robot tries once more. GIVE_UP: neither, the move fails as its robot reported it."
)
class MoveOutcome(str, Enum):
    THERE = "THERE"
    AGAIN = "AGAIN"
    GIVE_UP = "GIVE_UP"
