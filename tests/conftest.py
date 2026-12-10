"""A tiny local stub of the Places API (New), serving recorded fixtures.

The tests run fully offline. The stub also records the last request on the
server object so tests can assert on headers (API key, field mask) and on
the JSON body the client sent.

The stub behaves like the real API in the ways the suite depends on:

* It honours the ``X-Goog-FieldMask`` request header, returning only the
  fields the mask names, so a test can only see a field the client
  actually asked for (the fix for findings A2 and A3).
* Autocomplete predictions carry ``distanceMeters`` only when the request
  carried an ``origin``, as the API documents (finding A4). The value is
  computed from the request origin to the fixture place's location with
  the haversine formula, not a constant stand-in.
* The photo media route answers with an HTTP redirect to a second route
  that serves the image, and with ``skipHttpRedirect=true`` it answers
  with the documented JSON photo object instead (finding A7 with F8).

This stub has a drift pair, and examples/offline_stub.py carries
the same handler machinery for the standalone examples (audit
A50-096). A fix to the stub API behaviour here needs its twin
there, and the reverse.
"""

from __future__ import annotations

import gzip
import json
import math
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

import pytest

from placekit import Client
from placekit.exceptions import InvalidRequestError
from placekit.models import Place

FIXTURES = Path(__file__).parent / "fixtures"
RECORDED = FIXTURES / "recorded"

#: Photo URI the stub reports in its skipHttpRedirect JSON form. It points
#: at the stub's own image route so the value is followable in tests.
PHOTO_URI_PATH = "/photo-image"


def load_fixture(name: str) -> bytes:
    return (FIXTURES / name).read_bytes()


# Audit A50-189: the recorded corpus readers live here, in one
# home, instead of being written in each corpus test module.
def recorded_payload(name: str):
    data = json.loads((RECORDED / name).read_bytes())
    assert "fixtureMark" not in data
    return data


def recorded_place(name: str, index: int = 0) -> Place:
    payload = recorded_payload(name)
    places = payload["places"] if "places" in payload else [payload]
    return Place.from_api(places[index])


def _mask_paths(headers) -> list[str] | None:
    for key, value in headers.items():
        if key.lower() == "x-goog-fieldmask":
            return [path.strip() for path in value.split(",") if path.strip()]
    return None


def _filter_to_mask(value, mask: list[str]):
    """Filter a decoded JSON payload down to the paths a mask names.

    A path is a dot path such as ``places.displayName`` or ``id``. Listing
    a parent (``places`` or ``places.photos``) keeps the whole subtree.
    A bare ``*`` keeps everything.
    """
    if "*" in mask:
        return value
    paths = set(mask)

    def allowed(prefix: str, key: str) -> bool:
        full = f"{prefix}.{key}" if prefix else key
        # A field is kept when the mask names it exactly, names one of its
        # ancestors (keeping the whole subtree), or names something below
        # it (so its parents survive to reach the named leaf).
        return any(
            p == full or full.startswith(p + ".") or p.startswith(full + ".")
            for p in paths
        )

    def walk(node, prefix: str):
        if isinstance(node, dict):
            return {
                key: walk(child, f"{prefix}.{key}" if prefix else key)
                for key, child in node.items()
                if allowed(prefix, key)
            }
        if isinstance(node, list):
            return [walk(item, prefix) for item in node]
        return node

    return walk(value, "")


def _fixture_place_locations() -> dict[str, dict]:
    """Locations of the fixture places, keyed by place id.

    Drawn from the search and details fixtures, so the autocomplete stub
    measures distances to the same coordinates the rest of the suite
    serves.
    """
    locations: dict[str, dict] = {}
    details = json.loads(load_fixture("place_details.json"))
    for place in (details, *json.loads(load_fixture("text_search.json"))["places"]):
        if place.get("id") and place.get("location"):
            locations[place["id"]] = place["location"]
    return locations


def _haversine_meters(origin: dict, location: dict) -> int:
    """Great circle distance in whole meters between two lat/lng points."""
    lat1 = math.radians(origin["latitude"])
    lat2 = math.radians(location["latitude"])
    dlat = lat2 - lat1
    dlng = math.radians(location["longitude"] - origin["longitude"])
    a = (
        math.sin(dlat / 2) ** 2
        + math.cos(lat1) * math.cos(lat2) * math.sin(dlng / 2) ** 2
    )
    return int(math.floor(6371000 * 2 * math.asin(math.sqrt(a)) + 0.5))


def _filter_fixture(name: str, headers) -> bytes:
    mask = _mask_paths(headers)
    if mask is None:
        return load_fixture(name)
    data = json.loads(load_fixture(name))
    return json.dumps(_filter_to_mask(data, mask)).encode()


class StubHandler(BaseHTTPRequestHandler):
    server_version = "places-stub/1.0"
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):  # keep test output quiet
        pass

    # -- helpers -----------------------------------------------------------

    def _send(
        self,
        status: int,
        body: bytes,
        content_type: str = "application/json",
        headers: dict | None = None,
    ):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        for key, value in (headers or {}).items():
            self.send_header(key, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _send_raw(self) -> bool:
        """Serve the arbitrary response a test installed, if any.

        This is what lets the suite express divergent HTTP status and
        envelope pairs, and error envelopes on success statuses; the
        fixture routes alone can only serve congruent pairs.
        """
        raw = getattr(self.server, "raw_response", None)
        if raw is None:
            return False
        status, body, content_type, headers = raw
        self._send(status, body, content_type, headers)
        return True

    def _send_fixture(self, status: int, name: str, *, filter_mask: bool = False):
        if filter_mask:
            self._send(status, _filter_fixture(name, self.headers))
        else:
            self._send(status, load_fixture(name))

    def _record(self, body: bytes | None):
        self.server.last_request = {  # type: ignore[attr-defined]
            "method": self.command,
            "path": self.path,
            "headers": dict(self.headers.items()),
            "body": body,
        }

    # -- routes --------------------------------------------------------------

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length) if length else b""
        self._record(body)
        if self._send_raw():
            return
        path = urlparse(self.path).path
        payload = json.loads(body) if body else {}
        if path.endswith("places:searchText"):
            query = payload.get("textQuery", "")
            if "TRIGGER_QUOTA" in query:
                return self._send(
                    429,
                    load_fixture("error_quota.json"),
                    headers={"Retry-After": "7"},
                )
            if "TRIGGER_INVALID" in query:
                return self._send_fixture(400, "error_invalid.json")
            return self._send_fixture(200, "text_search.json", filter_mask=True)
        if path.endswith("places:searchNearby"):
            return self._send_fixture(200, "nearby_search.json", filter_mask=True)
        if path.endswith("places:autocomplete"):
            if not payload.get("input"):
                return self._send_fixture(400, "error_invalid.json")
            return self._send_autocomplete(payload)
        return self._send_fixture(404, "error_not_found.json")

    def _send_autocomplete(self, payload):
        # distanceMeters exists only when the request carried an origin.
        # The fixture ships without it; the stub computes it from the
        # request origin to each fixture place's location (finding A4
        # with F7), honouring the field mask when one was sent.
        data = json.loads(load_fixture("autocomplete.json"))
        mask = _mask_paths(self.headers)
        if mask is not None:
            data = _filter_to_mask(data, mask)
        distance_allowed = mask is None or any(
            path
            in (
                "*",
                "suggestions",
                "suggestions.placePrediction",
                "suggestions.placePrediction.distanceMeters",
            )
            for path in mask
        )
        origin = payload.get("origin")
        if origin and distance_allowed:
            locations = _fixture_place_locations()
            for suggestion in data.get("suggestions", []):
                prediction = suggestion.get("placePrediction")
                if prediction is None:
                    continue
                location = locations.get(prediction.get("placeId"))
                if location is not None:
                    prediction["distanceMeters"] = _haversine_meters(
                        origin, location
                    )
        self._send(200, json.dumps(data).encode())

    def do_GET(self):
        self._record(None)
        if self._send_raw():
            return
        parsed = urlparse(self.path)
        path = parsed.path
        if path == PHOTO_URI_PATH:
            return self._send(
                200, load_fixture("photo.png"), content_type="image/png"
            )
        if path.endswith("/media"):
            query = parse_qs(parsed.query)
            if "key" not in query:
                return self._send_fixture(400, "error_invalid.json")
            if "loop-photo" in path:
                # Redirect back to this same media URL forever; the
                # client must stop at its redirect limit, not hang.
                self.send_response(302)
                self.send_header("Location", self.path)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            host = self.headers.get("Host", "127.0.0.1")
            if query.get("skipHttpRedirect") == ["true"]:
                photo_name = path[path.index("places/") : -len("/media")]
                body = json.dumps(
                    {
                        "name": photo_name,
                        "photoUri": f"http://{host}{PHOTO_URI_PATH}",
                    }
                ).encode()
                return self._send(200, body)
            # Default behaviour is an HTTP redirect to the image, which the
            # client follows; the image bytes never come from this route.
            self.send_response(302)
            self.send_header("Location", f"http://{host}{PHOTO_URI_PATH}")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if "/places/" in path:
            place_id = path.rsplit("/", 1)[-1]
            if place_id == "missing-place":
                return self._send_fixture(404, "error_not_found.json")
            if place_id == "gzip-place":
                body = gzip.compress(_filter_fixture("place_details.json", self.headers))
                return self._send(
                    200, body, headers={"Content-Encoding": "gzip"}
                )
            if place_id == "drop-place":
                # Advertise a long error body, send a fragment of an
                # envelope, then close the connection mid-body. The
                # client knows the HTTP status and the read failure,
                # and must lose neither.
                self.send_response(500)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", "9999")
                self.end_headers()
                self.wfile.write(b'{"error": {"code": 500, "mess')
                self.wfile.flush()
                self.close_connection = True
                return
            if place_id == "denied-place":
                return self._send_fixture(403, "error_denied.json")
            if place_id == "unauthenticated-place":
                return self._send_fixture(401, "error_unauthenticated.json")
            return self._send_fixture(200, "place_details.json", filter_mask=True)
        return self._send_fixture(404, "error_not_found.json")


class _StubServer(ThreadingHTTPServer):
    request_queue_size = 64


@pytest.fixture(scope="session")
def stub_server():
    server = _StubServer(("127.0.0.1", 0), StubHandler)
    server.last_request = None  # type: ignore[attr-defined]
    server.raw_response = None  # type: ignore[attr-defined]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    yield server
    server.shutdown()
    thread.join(timeout=5)


@pytest.fixture()
def raw_response(stub_server):
    """Install an arbitrary response the stub serves on every route.

    Takes ``(status, body, content_type, headers)``; body may be str
    or bytes. Cleared after the test so routes return to the fixtures.
    """

    def set_raw(status, body, content_type="application/json", headers=None):
        if isinstance(body, str):
            body = body.encode()
        stub_server.raw_response = (status, body, content_type, headers or {})

    yield set_raw
    stub_server.raw_response = None


@pytest.fixture()
def base_url(stub_server) -> str:
    host, port = stub_server.server_address[:2]
    return f"http://{host}:{port}/v1"


@pytest.fixture()
def api_key() -> str:
    return "test-api-key"


@pytest.fixture()
def client(api_key, base_url) -> Client:
    return Client(api_key, base_url=base_url)


# Shared test helpers, given one home in audit round 6
# (A50-054 and A50-116). Each of these stood written out in two
# or more test modules, where the copies could drift without
# any test noticing. Modules import them from here by name.


def header(stub_server, name: str) -> str | None:
    """The recorded request header called ``name``, or None."""
    headers = stub_server.last_request["headers"]
    for key, value in headers.items():
        if key.lower() == name.lower():
            return value
    return None


def serve_details(raw_response, mutate) -> None:
    """Serve the details fixture with ``mutate`` applied to it."""
    data = json.loads(load_fixture("place_details.json"))
    mutate(data)
    raw_response(200, json.dumps(data).encode())


def envelope(details, code=400, status_text="INVALID_ARGUMENT", message="fv probe"):
    """A Google error envelope body carrying ``details``."""
    return json.dumps(
        {
            "error": {
                "code": code,
                "message": message,
                "status": status_text,
                "details": details,
            }
        }
    )


def raised(client, raw_response, body, http_status=400, exc_type=InvalidRequestError, headers=None):
    """Drive one text search against a raw body and return the error."""
    raw_response(http_status, body, headers=headers)
    with pytest.raises(exc_type) as excinfo:
        client.text_search("anything")
    return excinfo.value


def nested(depth: int):
    """A list nested ``depth`` levels deep around one string."""
    value = "x"
    for _ in range(depth):
        value = [value]
    return value
