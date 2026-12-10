"""Pytest fixtures exposing offline fake clients for downstream suites."""

from __future__ import annotations

from collections.abc import Iterator

import pytest

from .testing import FakeAsyncClient, FakeClient

__all__ = ["placekit_fake_async_client", "placekit_fake_client"]


@pytest.fixture
def placekit_fake_client() -> Iterator[FakeClient]:
    """Provide a fresh offline ``FakeClient`` and close it on teardown."""
    with FakeClient() as client:
        yield client


@pytest.fixture
def placekit_fake_async_client() -> Iterator[FakeAsyncClient]:
    """Provide a fresh offline ``FakeAsyncClient`` and close it on teardown."""
    client = FakeAsyncClient()
    try:
        yield client
    finally:
        client.close()
