"""Round 30 repair pins for the per loop pump registry.

The pump registry keys its pumps by event loop in a weak key
dictionary, which promises that an entry dies with its loop. The
landed pump held its own loop in a strong slot, so the value kept
its key alive and no entry could ever be released. Every loop
that served an async call was therefore retained for the life of
the process, which the audit red team measured at three hundred
entries after three hundred asyncio.run rounds. These pins hold
the repaired lifetime. A dead loop loses its entry, and the pump
machinery built on top stays quiet once its loop is gone.
"""

from __future__ import annotations

import asyncio
import gc
import time
import weakref
from typing import Any, Callable

from placekit.client import _PUMPS, _pump_for


def _wait_until(
    loop: asyncio.AbstractEventLoop,
    predicate: Callable[[], bool],
    timeout: float = 2.0,
) -> None:
    deadline = time.monotonic() + timeout
    while not predicate():
        if time.monotonic() >= deadline:
            break
        loop.run_until_complete(asyncio.sleep(0.005))


class _FakeHandle:
    """A native call handle stand in with the pump facing surface."""

    def __init__(self, done: bool, value: Any = None) -> None:
        self._done = done
        self._value = value
        self.aborted = False
        self.taken = 0

    def is_done(self) -> bool:
        return self._done

    def take_result(self) -> Any:
        self.taken += 1
        return self._value

    def abort(self) -> None:
        self.aborted = True


async def _pump_round(
    seen: list[weakref.ReferenceType[asyncio.AbstractEventLoop]] | None = None,
) -> Any:
    loop = asyncio.get_running_loop()
    if seen is not None:
        seen.append(weakref.ref(loop))
    future: asyncio.Future[Any] = loop.create_future()
    handle = _FakeHandle(done=True, value=("typed", "body", 200))
    _pump_for(loop).add(handle, future)
    return await future


def test_registry_releases_a_dead_loop() -> None:
    loop = asyncio.new_event_loop()
    pump = _pump_for(loop)
    assert loop in _PUMPS
    future: asyncio.Future[Any] = loop.create_future()
    pump.add(_FakeHandle(done=True, value=1), future)
    assert loop.run_until_complete(_await(future)) == 1
    assert pump.pending == {}
    loop.close()
    ref = weakref.ref(loop)
    del loop, future, pump
    gc.collect()
    # The release is asserted on this test's own loop, never on the
    # registry's size. The registry is shared by every test in the
    # worker, and a foreign entry dying during the collection above
    # moves the count without anything leaking, which is how this
    # test used to fail under load with its own loop correctly dead.
    # A weak key dictionary removes the entry in the moment its key
    # dies, so the loop's death is the release.
    assert ref() is None


def test_repeated_asyncio_run_rounds_leave_no_entries() -> None:
    seen: list[weakref.ReferenceType[asyncio.AbstractEventLoop]] = []
    for _ in range(25):
        assert asyncio.run(_pump_round(seen)) == ("typed", "body", 200)
    gc.collect()
    # Each round's loop is asserted dead on its own weak reference,
    # for the reason the dead loop test above gives. A pump that
    # held its loop strongly, the Round 30 defect these pins were
    # written against, would keep all twenty five alive.
    assert len(seen) == 25
    assert all(ref() is None for ref in seen)


def test_cancellation_removes_the_entry_and_aborts() -> None:
    loop = asyncio.new_event_loop()
    try:
        pump = _pump_for(loop)
        handle = _FakeHandle(done=False)
        future: asyncio.Future[Any] = loop.create_future()
        pump.add(handle, future)
        assert len(pump.pending) == 1
        future.cancel()
        loop.run_until_complete(asyncio.sleep(0))
        assert pump.pending == {}
        assert handle.aborted
        assert pump.timer is None
    finally:
        loop.close()


def test_timer_chain_stops_once_nothing_is_pending() -> None:
    loop = asyncio.new_event_loop()
    try:
        pump = _pump_for(loop)
        future: asyncio.Future[Any] = loop.create_future()
        pump.add(_FakeHandle(done=True, value=1), future)
        assert loop.run_until_complete(_await(future)) == 1
        assert pump.pending == {}
        _wait_until(loop, lambda: pump.timer is None and pump.step == 0)
        assert pump.timer is None
        assert pump.step == 0
    finally:
        loop.close()


def test_pump_stays_quiet_once_its_loop_is_gone() -> None:
    loop = asyncio.new_event_loop()
    pump = _pump_for(loop)
    future: asyncio.Future[Any] = loop.create_future()
    pump.add(_FakeHandle(done=True, value=1), future)
    assert loop.run_until_complete(_await(future)) == 1
    loop.close()
    ref = weakref.ref(loop)
    del loop, future
    gc.collect()
    assert ref() is None
    pump._kick()
    pump._poll()
    assert pump.timer is None


def test_registry_releases_a_loop_abandoned_mid_call() -> None:
    loop = asyncio.new_event_loop()
    pump = _pump_for(loop)
    assert loop in _PUMPS
    future: asyncio.Future[Any] = loop.create_future()
    pump.add(_FakeHandle(done=False), future)
    assert len(pump.pending) == 1
    ref = weakref.ref(loop)
    del loop, future, pump
    gc.collect()
    # The call never settles, so nothing drains the entry. The
    # release has to come from the pump holding nothing strongly
    # that reaches the loop, not from the entry being emptied.
    assert ref() is None


def test_poll_aborts_a_call_whose_future_was_dropped() -> None:
    loop = asyncio.new_event_loop()
    try:
        pump = _pump_for(loop)
        handle = _FakeHandle(done=False)
        future: asyncio.Future[Any] = loop.create_future()
        pump.add(handle, future)
        assert len(pump.pending) == 1
        del future
        gc.collect()
        _wait_until(loop, lambda: pump.pending == {} and handle.aborted)
        assert pump.pending == {}
        assert handle.aborted
    finally:
        loop.close()


class _RaisingAbortHandle(_FakeHandle):
    """A handle whose abort raises, the A50-124 starvation shape."""

    def abort(self) -> None:
        raise RuntimeError("abort failed")


def test_poll_rearm_survives_a_raising_abort() -> None:
    loop = asyncio.new_event_loop()
    try:
        captured: list[dict[str, Any]] = []
        loop.set_exception_handler(lambda _loop, ctx: captured.append(ctx))
        pump = _pump_for(loop)
        raising = _RaisingAbortHandle(done=False)
        dropped: asyncio.Future[Any] = loop.create_future()
        pump.add(raising, dropped)
        del dropped
        sibling = _FakeHandle(done=True, value=7)
        future: asyncio.Future[Any] = loop.create_future()
        pump.add(sibling, future)
        gc.collect()
        _wait_until(
            loop, lambda: pump.pending == {} and future.done() and len(captured) == 1
        )
        assert pump.pending == {}
        assert future.done() and future.result() == 7
        assert len(captured) == 1
        assert isinstance(captured[0]["exception"], RuntimeError)
    finally:
        loop.close()


async def _await(future: asyncio.Future[Any]) -> Any:
    return await future
