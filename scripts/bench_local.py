"""Local deterministic throughput benchmark for placekit core operations."""

from __future__ import annotations

import asyncio
import json
from pathlib import Path
import platform
import sys
import time

from placekit import AsyncClient, Client, FieldMask, Place, address, mask_tier
from examples.offline_stub import serve

RICHEST = Path(__file__).resolve().parent.parent / "tests" / "fixtures" / "recorded" / "recorded_P15_richest_mall_store.json"


def bench(name: str, iterations: int, fn) -> tuple[float, float]:
    for _ in range(min(50, iterations)):
        fn()
    t0 = time.perf_counter()
    for _ in range(iterations):
        fn()
    elapsed = time.perf_counter() - t0
    ops = iterations / elapsed
    us = (elapsed / iterations) * 1_000_000.0
    print(f"{name:34s} {ops:10.0f} ops/sec  ({us:7.2f} us/op)")
    return ops, us


def main() -> None:
    print(
        f"Environment: Python {sys.version.split()[0]} on {platform.machine()} ({platform.system()})"
    )
    payload = json.loads(RICHEST.read_bytes())
    place = Place.from_api(payload)
    mask_paths = list(FieldMask.details_enterprise().paths)

    bench("FieldMask.details_pro().billing_tier", 10_000, lambda: FieldMask.details_pro().billing_tier)
    bench("mask_tier(details_enterprise)", 10_000, lambda: mask_tier(mask_paths, endpoint="place_details"))
    bench("address.resolve_city(richest)", 10_000, lambda: address.resolve_city(place))
    bench("Place.from_api(richest_mall_store)", 2_000, lambda: Place.from_api(payload))
    bench("Place.to_legacy_details()", 10_000, place.to_legacy_details)

    server, base_url = serve()
    try:
        client = Client("bench-key", base_url=base_url)
        bench("Client.place_details(loopback)", 300, lambda: client.place_details("ChIJrTLr-GyuEmsRBfy61i59si0"))
        client.close()

        async def run_async_batch() -> float:
            ac = AsyncClient("bench-key", base_url=base_url)
            sem = asyncio.Semaphore(16)

            async def one() -> None:
                async with sem:
                    await ac.place_details("ChIJrTLr-GyuEmsRBfy61i59si0")

            try:
                await ac.place_details("ChIJrTLr-GyuEmsRBfy61i59si0")
                t0 = time.perf_counter()
                await asyncio.gather(*(one() for _ in range(100)))
                return time.perf_counter() - t0
            finally:
                ac.close()

        dt = asyncio.run(run_async_batch())
        print(f"{'AsyncClient.place_details x100':34s} {100.0 / dt:10.0f} ops/sec  ({(dt / 100.0) * 1e6:7.2f} us/op avg)")
    finally:
        server.shutdown()


if __name__ == "__main__":
    main()
