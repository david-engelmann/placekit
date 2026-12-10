"""Tests for v0.3.0 production features across sync and async surfaces."""

from __future__ import annotations

import asyncio
from http.server import BaseHTTPRequestHandler, HTTPServer
import inspect
import json
from pathlib import Path
import threading
import time

import pytest

from conftest import FIXTURES, PHOTO_URI_PATH, header, load_fixture
from placekit import (
    AsyncClient,
    Client,
    ConfigError,
    FieldMask,
    NetworkError,
    RateLimitError,
    RequestEvent,
    RetryPolicy,
    SessionToken,
    TimeZone,
    mask_tier,
    new_session_token,
    to_legacy_details,
)
from placekit.fields import (
    DETAILS_ATMOSPHERE_FIELDS,
    DETAILS_ENTERPRISE_FIELDS,
    DETAILS_ESSENTIALS_FIELDS,
    DETAILS_IDS_ONLY_FIELDS,
    DETAILS_PRO_FIELDS,
    NEARBY_SEARCH_FIELDS,
    PLACE_DETAILS_FIELDS,
    SEARCH_ATMOSPHERE_FIELDS,
    SEARCH_ENTERPRISE_FIELDS,
    SEARCH_ESSENTIALS_FIELDS,
    SEARCH_IDS_ONLY_FIELDS,
    SEARCH_PRO_FIELDS,
    TEXT_SEARCH_FIELDS,
)
from placekit.models import PhotoMedia, PhotoUriResult, Place
from placekit.testing import (
    FakeAsyncClient,
    FakeClient,
    RecordedCall,
    sample_autocomplete_dict,
    sample_place_dict,
    sample_text_search_dict,
)


def test_sync_client_allow_in_event_loop_opt_in(api_key, base_url):
    async def check_refused():
        client = Client(api_key, base_url=base_url)
        try:
            with pytest.raises(ConfigError):
                client.text_search("cafes")
        finally:
            client.close()

    asyncio.run(check_refused())

    async def check_allowed():
        client = Client(api_key, base_url=base_url, allow_in_event_loop=True)
        try:
            res = client.text_search("cafes in Sydney")
            assert res.places
            cid = client.current_place_id(res.places[0])
            assert cid == res.places[0].id
        finally:
            client.close()

    asyncio.run(check_allowed())

    with pytest.raises(ConfigError):
        Client(api_key, allow_in_event_loop="yes")  # type: ignore[arg-type]


def test_on_request_hook_sync_and_async_never_leaks_key(
    api_key, base_url, raw_response
):
    secret = "super-secret-api-key-12345"
    events: list[RequestEvent] = []
    client = Client(secret, base_url=base_url, on_request=events.append)
    try:
        raw_response(
            200,
            load_fixture("place_details.json"),
            headers={"x-goog-request-id": "req-sync-001"},
        )
        client.place_details("ChIJrTLr-GyuEmsRBfy61i59si0")
        assert len(events) == 1
        ev = events[0]
        assert ev.endpoint == "place_details"
        assert ev.field_mask == "id,name"
        assert ev.status == 200
        assert ev.google_status is None
        assert ev.request_id == "req-sync-001"
        assert ev.latency_ms >= 0.0
        assert ev.attempt == 1
        assert ev.error is None
        assert secret not in repr(ev)

        raw_response(
            429,
            load_fixture("error_quota.json"),
            headers={"x-request-id": "req-err-429", "Retry-After": "3"},
        )
        with pytest.raises(RateLimitError) as excinfo:
            client.text_search("quota")
        assert excinfo.value.request_id == "req-err-429"
        err_ev = events[-1]
        assert err_ev.endpoint == "text_search"
        assert err_ev.field_mask == "places.id,places.name,nextPageToken"
        assert err_ev.status == 429
        assert err_ev.google_status == "RESOURCE_EXHAUSTED"
        assert err_ev.request_id == "req-err-429"
        assert err_ev.attempt == 1
        assert isinstance(err_ev.error, RateLimitError)
        assert secret not in repr(err_ev)
    finally:
        client.close()

    async def run_async_hook():
        async_events: list[RequestEvent] = []

        async def async_hook(ev: RequestEvent) -> None:
            await asyncio.sleep(0)
            async_events.append(ev)

        raw_response(
            200,
            load_fixture("place_details.json"),
            headers={"x-goog-request-id": "req-async-002"},
        )
        async with AsyncClient(secret, base_url=base_url, on_request=async_hook) as ac:
            await ac.place_details("ChIJrTLr-GyuEmsRBfy61i59si0")
        assert len(async_events) == 1
        assert async_events[0].request_id == "req-async-002"
        assert secret not in repr(async_events[0])

    asyncio.run(run_async_hook())

    with pytest.raises(ConfigError):
        Client(api_key, on_request="not-callable")  # type: ignore[arg-type]


def test_ids_only_defaults_presets_and_mask_tier():
    assert TEXT_SEARCH_FIELDS == SEARCH_IDS_ONLY_FIELDS == (
        "places.id",
        "places.name",
        "nextPageToken",
    )
    assert NEARBY_SEARCH_FIELDS == ("places.id", "places.name")
    assert PLACE_DETAILS_FIELDS == DETAILS_IDS_ONLY_FIELDS == ("id", "name")

    assert FieldMask.search_ids_only().billing_tier == "ids_only"
    assert FieldMask.search_essentials().billing_tier == "pro"
    assert FieldMask.search_pro().billing_tier == "pro"
    assert FieldMask.search_enterprise().billing_tier == "enterprise"
    assert FieldMask.search_atmosphere().billing_tier == "enterprise_atmosphere"

    assert FieldMask.details_ids_only().billing_tier == "ids_only"
    assert FieldMask.details_essentials().billing_tier == "essentials"
    assert FieldMask.details_pro().billing_tier == "pro"
    assert FieldMask.details_enterprise().billing_tier == "enterprise"
    assert FieldMask.details_atmosphere().billing_tier == "enterprise_atmosphere"

    assert mask_tier(["id", "formattedAddress"]) == "essentials"
    assert mask_tier(["places.id", "places.formattedAddress"]) == "pro"
    assert mask_tier(["places.formattedAddress"], endpoint="text_search") == "pro"
    assert mask_tier(["formattedAddress"], endpoint="place_details") == "essentials"
    assert mask_tier(["formattedAddress"], endpoint="text_search") == "unknown"
    assert mask_tier(["id", "futureUnknownField"]) == "unknown"

    assert tuple(SEARCH_ESSENTIALS_FIELDS)
    assert tuple(SEARCH_PRO_FIELDS)
    assert tuple(SEARCH_ENTERPRISE_FIELDS)
    assert tuple(SEARCH_ATMOSPHERE_FIELDS)
    assert tuple(DETAILS_ESSENTIALS_FIELDS)
    assert tuple(DETAILS_PRO_FIELDS)
    assert tuple(DETAILS_ENTERPRISE_FIELDS)
    assert tuple(DETAILS_ATMOSPHERE_FIELDS)

    base = FieldMask.details_ids_only()
    expanded = base.with_fields("displayName", "rating")
    assert expanded.billing_tier == "enterprise"
    trimmed = expanded.without_fields("rating")
    assert trimmed.billing_tier == "pro"
    merged = FieldMask("id") | FieldMask("name", "timeZone")
    assert merged.paths == ("id", "name", "timeZone")
    assert merged.billing_tier == "pro"


def test_client_wide_language_and_region_defaults(api_key, base_url, stub_server):
    client = Client(api_key, base_url=base_url, language="en", region="us")
    try:
        client.text_search("coffee")
        body = json.loads(stub_server.last_request["body"])
        assert body["languageCode"] == "en"
        assert body["regionCode"] == "us"

        client.place_details("ChIJrTLr-GyuEmsRBfy61i59si0")
        assert "languageCode=en" in stub_server.last_request["path"]
        assert "regionCode=us" in stub_server.last_request["path"]

        client.place_details(
            "ChIJrTLr-GyuEmsRBfy61i59si0", language="ja", region="JP"
        )
        assert "languageCode=ja" in stub_server.last_request["path"]
        assert "regionCode=JP" in stub_server.last_request["path"]

        client.autocomplete("Bianco")
        ac_body = json.loads(stub_server.last_request["body"])
        assert ac_body["languageCode"] == "en"
        assert ac_body["regionCode"] == "us"
    finally:
        client.close()


def test_to_legacy_details_adapter():
    raw_place = json.loads(load_fixture("place_details.json"))
    raw_place["priceLevel"] = "PRICE_LEVEL_MODERATE"
    raw_place["utcOffsetMinutes"] = 600
    place = Place.from_api(raw_place)
    legacy = place.to_legacy_details()
    assert legacy == to_legacy_details(place)
    assert legacy["place_id"] == "ChIJrTLr-GyuEmsRBfy61i59si0"
    assert legacy["name"] == "Bianco Latte"
    assert legacy["formatted_address"] == raw_place["formattedAddress"]
    assert legacy["international_phone_number"] == "+61 2 5550 1234"
    assert legacy["formatted_phone_number"] == "(02) 5550 1234"
    assert legacy["website"] == "https://example.com/"
    assert legacy["url"] == "https://maps.google.com/?cid=1234567890"
    assert legacy["price_level"] == 2
    assert legacy["utc_offset"] == 600
    assert legacy["geometry"]["location"] == {
        "lat": -33.866784,
        "lng": 151.20713,
    }
    assert "northeast" in legacy["geometry"]["viewport"]
    assert "southwest" in legacy["geometry"]["viewport"]
    assert legacy["opening_hours"]["open_now"] is True
    assert len(legacy["opening_hours"]["weekday_text"]) == 7
    assert legacy["opening_hours"]["periods"][0]["open"] == {"day": 3, "time": "0700"}
    assert legacy["address_components"][0]["long_name"]
    assert legacy["photos"][0]["photo_reference"].startswith("places/")
    assert "html_attributions" in legacy["photos"][0]

    with pytest.raises(ConfigError):
        to_legacy_details("not-a-place")  # type: ignore[arg-type]


def test_current_place_id_and_moved_place(api_key, base_url, raw_response, stub_server):
    client = Client(api_key, base_url=base_url)
    try:
        raw_response(
            200,
            json.dumps(
                {
                    "id": "ChIJold",
                    "name": "places/ChIJold",
                    "movedPlace": "places/ChIJnew",
                    "movedPlaceId": "ChIJnew",
                }
            ),
        )
        resolved = client.current_place_id("ChIJold")
        assert resolved == "ChIJnew"
        assert header(stub_server, "X-Goog-FieldMask") == "id,movedPlaceId"

        raw_response(200, json.dumps({"id": "ChIJsame", "name": "places/ChIJsame"}))
        assert client.current_place_id("ChIJsame") == "ChIJsame"
    finally:
        client.close()


def test_place_photo_uri_and_batch_place_photos(api_key, base_url):
    events: list[RequestEvent] = []
    client = Client(api_key, base_url=base_url, on_request=events.append)
    try:
        details = client.place_details(
            "ChIJrTLr-GyuEmsRBfy61i59si0", fields=["id", "photos"]
        )
        photo = details.photos[0]

        uri_res = client.place_photo_uri(photo, max_width_px=640)
        assert isinstance(uri_res, PhotoUriResult)
        assert uri_res.photo_uri.endswith(PHOTO_URI_PATH)

        events.clear()
        batch = client.place_photos(
            [photo, photo.name, photo],
            max_width_px=400,
            max_concurrency=2,
        )
        assert len(batch) == 3
        assert all(isinstance(item, PhotoMedia) for item in batch)
        assert all(len(item.content) > 100 for item in batch)
        assert len(events) == 3
        assert client.place_photos([]) == []
    finally:
        client.close()

    async def run_async():
        async with AsyncClient(api_key, base_url=base_url) as ac:
            details = await ac.place_details(
                "ChIJrTLr-GyuEmsRBfy61i59si0", fields=["id", "photos"]
            )
            uri_res = await ac.place_photo_uri(details.photos[0], max_width_px=500)
            assert isinstance(uri_res, PhotoUriResult)
            medias = await ac.place_photos(
                [details.photos[0], details.photos[0].name],
                max_width_px=300,
                max_concurrency=2,
            )
            assert len(medias) == 2
            assert all(isinstance(item, PhotoMedia) for item in medias)

    asyncio.run(run_async())


def test_timezone_version_decodes():
    tz = TimeZone.from_api({"id": "Europe/London", "version": "2025b"})
    assert tz.id == "Europe/London"
    assert tz.version == "2025b"


def test_retry_policy_respects_retry_after_and_off_by_default(
    api_key, base_url, monkeypatch
):
    attempts = 0
    slept: list[float] = []

    class RetryHandler(BaseHTTPRequestHandler):
        def do_POST(self):
            nonlocal attempts
            attempts += 1
            if attempts < 3:
                body = load_fixture("error_quota.json")
                self.send_response(429)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Retry-After", "2")
                self.end_headers()
                self.wfile.write(body)
                return
            body = load_fixture("text_search.json")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = HTTPServer(("127.0.0.1", 0), RetryHandler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    retry_url = f"http://127.0.0.1:{server.server_address[1]}/v1"
    try:
        # Off by default: 1 attempt then raises.
        no_retry = Client(api_key, base_url=retry_url)
        with pytest.raises(RateLimitError):
            no_retry.text_search("cafes")
        assert attempts == 1
        no_retry.close()

        # Opt-in RetryPolicy retries and honours retry_after.
        attempts = 0
        monkeypatch.setattr(time, "sleep", slept.append)
        events: list[RequestEvent] = []
        policy = RetryPolicy(max_retries=3, initial_backoff=0.1, jitter=False)
        retrying = Client(
            api_key, base_url=retry_url, retry=policy, on_request=events.append
        )
        res = retrying.text_search("cafes")
        assert len(res.places) == 2
        assert attempts == 3
        assert len(slept) == 2
        assert slept[0] == 2.0
        assert [e.attempt for e in events] == [1, 2, 3]
        assert events[-1].error is None
        retrying.close()
    finally:
        server.shutdown()
        thread.join(timeout=5)


def test_per_call_timeout_and_session_token_and_early_cities_check(
    api_key, base_url, stub_server
):
    class SlowHandler(BaseHTTPRequestHandler):
        def do_POST(self):
            time.sleep(0.35)
            body = load_fixture("text_search.json")
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = HTTPServer(("127.0.0.1", 0), SlowHandler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    slow_url = f"http://127.0.0.1:{server.server_address[1]}/v1"
    try:
        client = Client(api_key, base_url=slow_url, timeout=10.0)
        with pytest.raises(NetworkError):
            client.text_search("cafes", timeout=0.05)
        client.close()
    finally:
        server.shutdown()
        thread.join(timeout=5)

    client = Client(api_key, base_url=base_url)
    try:
        token = new_session_token()
        assert isinstance(token, SessionToken)
        client.autocomplete("Bianco", session_token=token)
        ac_body = json.loads(stub_server.last_request["body"])
        assert ac_body["sessionToken"] == token.value

        client.place_details("ChIJrTLr-GyuEmsRBfy61i59si0", session_token=token)
        assert f"sessionToken={token.value}" in stub_server.last_request["path"]

        with pytest.raises(ConfigError):
            SessionToken("")

        stub_server.last_request = None
        with pytest.raises(ConfigError):
            client.autocomplete("Paris", included_primary_types=["(cities)", "cafe"])
        assert stub_server.last_request is None
    finally:
        client.close()


def test_explicit_proxy_option_and_validation(api_key, base_url):
    with pytest.raises(ConfigError):
        Client(api_key, base_url=base_url, proxy="not-a-valid-proxy-url")

    proxy_hits: list[str] = []

    class ProxyHandler(BaseHTTPRequestHandler):
        def do_POST(self):
            proxy_hits.append(self.path)
            body = load_fixture("text_search.json")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    proxy_srv = HTTPServer(("127.0.0.1", 0), ProxyHandler)
    thread = threading.Thread(target=proxy_srv.serve_forever, daemon=True)
    thread.start()
    proxy_url = f"http://127.0.0.1:{proxy_srv.server_address[1]}"
    try:
        client = Client(
            api_key,
            base_url="http://127.0.0.1:9/v1",
            proxy=proxy_url,
        )
        res = client.text_search("cafes")
        assert len(res.places) == 2
        assert proxy_hits
        client.close()
    finally:
        proxy_srv.shutdown()
        thread.join(timeout=5)


def test_placekit_testing_module_and_fixtures(
    placekit_fake_client: FakeClient,
    placekit_fake_async_client: FakeAsyncClient,
):
    assert inspect.signature(Client.place_details).parameters.keys() == inspect.signature(
        FakeClient.place_details
    ).parameters.keys()

    placekit_fake_client.add_json_file(
        "place_details", FIXTURES / "place_details.json"
    )
    place = placekit_fake_client.place_details("ChIJrTLr-GyuEmsRBfy61i59si0")
    assert place.id == "ChIJrTLr-GyuEmsRBfy61i59si0"
    assert isinstance(placekit_fake_client.calls[0], RecordedCall)
    placekit_fake_client.assert_max_tier("ids_only")

    placekit_fake_client.place_details("ChIJx", fields=FieldMask.details_pro())
    with pytest.raises(AssertionError):
        placekit_fake_client.assert_max_tier("essentials")
    placekit_fake_client.assert_max_tier("pro")

    default_fake = FakeClient(
        responses={
            "text_search": sample_text_search_dict(),
            "place_details": sample_place_dict(moved_place_id="ChIJMoved"),
            "autocomplete": sample_autocomplete_dict(),
        },
        language="en",
        region="us",
    )
    assert default_fake.current_place_id("ChIJOrig") == "ChIJMoved"
    assert default_fake.calls[-1].language == "en"
    assert default_fake.place_photo_uri("places/x/photos/y", max_width_px=200).photo_uri
    assert len(default_fake.place_photos(["places/x/photos/y"], max_width_px=200)) == 1

    async def run_fake_async():
        placekit_fake_async_client.add_response(
            "place_details", sample_place_dict(place_id="ChIJAsync")
        )
        p = await placekit_fake_async_client.place_details("ChIJAsync")
        assert p.id == "ChIJAsync"
        placekit_fake_async_client.assert_max_tier("ids_only")

    asyncio.run(run_fake_async())
