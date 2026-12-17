"""A person's own agent and inbox (``facade.humans``)."""

from typing import cast

import strawberry
from kante.types import Info

from facade import enums, humans, locks, scalars, types
from facade.caller_context import CallerContext
from facade.json_types import JSONObject


@strawberry.input(description="A task in your inbox.")
class HumanTaskInput:
    task: strawberry.ID


@strawberry.input(description="Finish a task in your inbox with the action's returns.")
class CompleteHumanTaskInput:
    task: strawberry.ID
    returns: scalars.Args | None = None


@strawberry.input(description="Turn down a task in your inbox.")
class DeclineHumanTaskInput:
    task: strawberry.ID
    reason: str | None = None


@strawberry.input(description='Take on a dependency yourself ("Do it myself").')
class DoItMyselfInput:
    dependency: strawberry.ID


@strawberry.input(description="Do a held move yourself.")
class TakeOverInput:
    task: strawberry.ID
    rest_of_run: bool = strawberry.field(
        default=False,
        description="Also everything the run still asks of that dependency, until it ends.",
    )


@strawberry.input(description="Drop something you took on.")
class ForgetByHandInput:
    implementation: strawberry.ID


def ensure_human_agent(info: Info) -> types.Agent:
    return cast("types.Agent", humans.ensure_human_agent(CallerContext.from_info(info)))


def do_it_myself(info: Info, input: DoItMyselfInput) -> types.Agent:
    return cast(
        "types.Agent",
        humans.do_it_myself(CallerContext.from_info(info), str(input.dependency)),
    )


def take_over(info: Info, input: TakeOverInput) -> types.Task:
    return cast(
        "types.Task",
        humans.take_over(
            CallerContext.from_info(info), str(input.task), input.rest_of_run
        ),
    )


@strawberry.input(description="Say how a move that failed halfway goes on.")
class SettleMoveInput:
    task: strawberry.ID
    outcome: enums.MoveOutcome


def settle_move(info: Info, input: SettleMoveInput) -> types.Task:
    return cast(
        "types.Task",
        humans.settle_move(
            CallerContext.from_info(info), str(input.task), input.outcome
        ),
    )


@strawberry.input(description="Break a lock a task asked for.")
class BreakLockInput:
    lock: strawberry.ID
    confirmed: bool = strawberry.field(
        default=False,
        description="You see that nothing moves any more: needed where an agent never said that it stopped.",
    )


def break_lock(info: Info, input: BreakLockInput) -> types.Task:
    return cast(
        "types.Task",
        locks.break_lock(
            CallerContext.from_info(info), str(input.lock), input.confirmed
        ),
    )


def forget_by_hand(info: Info, input: ForgetByHandInput) -> types.Agent:
    return cast(
        "types.Agent",
        humans.forget(CallerContext.from_info(info), str(input.implementation)),
    )


def start_human_task(info: Info, input: HumanTaskInput) -> types.Task:
    return cast(
        "types.Task",
        humans.report(CallerContext.from_info(info), str(input.task), "START"),
    )


def complete_human_task(info: Info, input: CompleteHumanTaskInput) -> types.Task:
    return cast(
        "types.Task",
        humans.report(
            CallerContext.from_info(info),
            str(input.task),
            "COMPLETE",
            returns=cast("JSONObject", input.returns or {}),
        ),
    )


def decline_human_task(info: Info, input: DeclineHumanTaskInput) -> types.Task:
    return cast(
        "types.Task",
        humans.report(
            CallerContext.from_info(info),
            str(input.task),
            "DECLINE",
            reason=input.reason,
        ),
    )


def human_task_token(info: Info, input: HumanTaskInput) -> str | None:
    return humans.task_token(CallerContext.from_info(info), str(input.task))
