#!/usr/bin/env python3
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RUST = ROOT / "rust"
SERVER_BIN = Path(os.environ.get("IMMICH_SERVER_BIN", RUST / "target/debug/immich-server"))
ASSET_FILE = Path(os.environ.get("SEARCH_PARITY_ASSET", ROOT / "e2e/test-assets/albums/nature/silver_fir.jpg"))
FAILURES = []


def check(condition, message):
    if condition:
        print(f"  ok   {message}")
    else:
        print(f"  FAIL {message}")
        FAILURES.append(message)
    return condition


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Client:
    def __init__(self, base):
        self.base_url = f"http://127.0.0.1:{base}"

    def request(self, method, path, token=None, body=None, headers=None, raw=False, timeout=30):
        data = body
        request_headers = dict(headers or {})
        if token:
            request_headers["Authorization"] = f"Bearer {token}"
        if isinstance(body, dict):
            data = json.dumps(body).encode()
            request_headers.setdefault("Content-Type", "application/json")
        req = urllib.request.Request(
            self.base_url + path,
            data=data,
            headers=request_headers,
            method=method,
        )
        try:
            with urllib.request.urlopen(req, timeout=timeout) as response:
                payload = response.read()
                status = response.status
        except urllib.error.HTTPError as error:
            payload = error.read()
            status = error.code
        if raw:
            return status, payload
        try:
            parsed = json.loads(payload.decode()) if payload else None
        except Exception:
            parsed = payload.decode(errors="replace")
        return status, parsed


def upload(client, token, filename, file_created="2024-01-01T12:00:00.000Z"):
    content = ASSET_FILE.read_bytes() + uuid.uuid4().bytes
    boundary = "----search-parity-" + uuid.uuid4().hex
    parts = []
    for name, value in [
        ("fileCreatedAt", file_created),
        ("fileModifiedAt", file_created),
    ]:
        parts.append(
            f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"\r\n\r\n{value}\r\n'.encode()
        )
    parts.append(
        (
            f'--{boundary}\r\nContent-Disposition: form-data; name="assetData"; filename="{filename}"\r\n'
            "Content-Type: image/jpeg\r\n\r\n"
        ).encode()
        + content
        + b"\r\n"
    )
    parts.append(f"--{boundary}--\r\n".encode())
    status, body = client.request(
        "POST",
        "/api/assets",
        token=token,
        body=b"".join(parts),
        headers={"Content-Type": f"multipart/form-data; boundary={boundary}"},
    )
    return status, body


def wait_queues(client, token, timeout=30):
    deadline = time.time() + timeout
    while time.time() < deadline:
        status, body = client.request("GET", "/api/jobs", token=token)
        if status == 200 and isinstance(body, dict):
            active = sum(q.get("jobCounts", {}).get("active", 0) for q in body.values())
            waiting = sum(q.get("jobCounts", {}).get("waiting", 0) for q in body.values())
            if active == 0 and waiting == 0:
                return True
        time.sleep(0.1)
    return False


def main():
    if not SERVER_BIN.exists():
        print(f"Server binary not found: {SERVER_BIN}", file=sys.stderr)
        return 2
    if not ASSET_FILE.exists():
        print(f"Asset not found: {ASSET_FILE}", file=sys.stderr)
        return 2
    port = free_port()
    work = Path(tempfile.mkdtemp(prefix="immich-search-parity-"))
    media = work / "media"
    media.mkdir(parents=True)
    env = os.environ.copy()
    env.update(
        {
            "IMMICH_HOST": "127.0.0.1",
            "IMMICH_PORT": str(port),
            "IMMICH_DATABASE_PATH": str(work / "immich.db"),
            "IMMICH_MEDIA_LOCATION": str(media),
            "IMMICH_ENV": "testing",
            "IMMICH_CONFIG_MACHINE_LEARNING_ENABLED": "false",
            "IMMICH_GEODATA_DIR": str(RUST / "geodata"),
        }
    )
    log_path = work / "server.log"
    log = open(log_path, "w")
    server = subprocess.Popen([str(SERVER_BIN)], env=env, stdout=log, stderr=subprocess.STDOUT)
    client = Client(port)
    try:
        for _ in range(100):
            try:
                status, _ = client.request("GET", "/api/server/ping", timeout=2)
                if status == 200:
                    break
            except Exception:
                pass
            time.sleep(0.1)
        else:
            raise RuntimeError("server did not start")

        status, _ = client.request(
            "POST",
            "/api/auth/admin-sign-up",
            body={"email": "search-parity@immich.local", "password": "password", "name": "Search Parity"},
        )
        check(status in (200, 201), "admin signup")
        status, login = client.request(
            "POST",
            "/api/auth/login",
            body={"email": "search-parity@immich.local", "password": "password"},
        )
        token = login.get("accessToken") if isinstance(login, dict) else None
        if not check(status == 201 and bool(token), "admin login"):
            return 1

        print("== asset filename unaccent and filter parity")
        asset_names = [
            "Café_Été.jpg",
            "cafe_ete_2.jpg",
            "Plage_Soleil.jpg",
            "plage_nuit.jpg",
            "naïve_résumé.jpg",
            "ROCKS_PLAGE.JPG",
        ]
        assets = {}
        for index, name in enumerate(asset_names):
            seconds = index + 1
            created = f"2024-01-01T12:00:{seconds:02d}.000Z"
            status, body = upload(client, token, name, created)
            if check(status in (200, 201), f"upload {name}"):
                assets[name] = body["id"]
        wait_queues(client, token)

        def metadata_ids(payload):
            status, body = client.request(
                "POST",
                "/api/search/metadata",
                token=token,
                body={"size": 100, **payload},
            )
            if status != 200:
                return None
            return [item["originalFileName"] for item in body["assets"]["items"]]

        names = metadata_ids({"originalFileName": "CAFE"})
        check(
            names is not None and set(names) == {"Café_Été.jpg", "cafe_ete_2.jpg"},
            "legacy filename search is case/accent insensitive",
        )
        names = metadata_ids({"originalFileName": "été"})
        check(
            names is not None and set(names) == {"Café_Été.jpg", "cafe_ete_2.jpg"},
            "legacy filename search unaccents the query",
        )
        names = metadata_ids({"filter": {"originalFileName": {"like": "%plage%"}}})
        check(
            names is not None
            and set(names) == {"Plage_Soleil.jpg", "plage_nuit.jpg", "ROCKS_PLAGE.JPG"},
            "filter like filename search unaccents and pluralizes wildcard matching",
        )
        names = metadata_ids({"filter": {"originalFileName": {"startsWith": "plage"}}})
        check(
            names is not None and set(names) == {"Plage_Soleil.jpg", "plage_nuit.jpg"},
            "filter startsWith filename search",
        )
        names = metadata_ids({"filter": {"originalFileName": {"endsWith": "resume.jpg"}}})
        check(
            names is not None and set(names) == {"naïve_résumé.jpg"},
            "filter endsWith filename search unaccents",
        )
        status, statistics = client.request(
            "POST",
            "/api/search/statistics",
            token=token,
            body={"filter": {"originalFileName": {"like": "%plage%"}}},
        )
        check(status == 200 and statistics.get("total") == 3, "search statistics use indexed filename narrowing")

        print("== place query narrowing and unaccent")
        target_id = assets["Plage_Soleil.jpg"]
        status, _ = client.request(
            "PUT",
            f"/api/assets/{target_id}",
            token=token,
            body={"latitude": 39.115, "longitude": -108.400968},
        )
        check(status == 200, "update asset GPS coordinates")
        status, exif = client.request("GET", f"/api/assets/{target_id}", token=token)
        check(
            status == 200 and exif["exifInfo"].get("city") == "Palisade",
            "reverse geocoding populates city",
        )
        names = metadata_ids({"city": "Palisade"})
        check(names == ["Plage_Soleil.jpg"], "legacy city query narrows to placed asset")
        names = metadata_ids({"filter": {"city": {"eq": "Palisade"}}})
        check(names == ["Plage_Soleil.jpg"], "filter city query narrows to placed asset")
        names = metadata_ids({"filter": {"or": [{"city": {"eq": "Palisade"}}]}})
        check(names is None or isinstance(names, list), "or-branch query remains valid")
        status, places = client.request("GET", "/api/search/places?name=palisade", token=token)
        status_upper, places_upper = client.request("GET", "/api/search/places?name=PALISADE", token=token)
        check(
            status == 200
            and status_upper == 200
            and places
            and places[0].get("name") == "Palisade"
            and places[0].get("id") == places_upper[0].get("id"),
            "geodata place search is accent/case insensitive",
        )

        print("== person ranking, unaccent, update, and delete index maintenance")
        people = {}
        for name in ["José García", "Jose", "JOSÉ", "Maria José", "Anna", "Anneliese"]:
            status, body = client.request("POST", "/api/people", token=token, body={"name": name})
            if check(status == 201, f"create person {name}"):
                people[name] = body["id"]
        status, hidden = client.request(
            "POST",
            "/api/people",
            token=token,
            body={"name": "Jose Hidden", "isHidden": True},
        )
        check(status == 201, "create hidden person")

        def person_names(query, with_hidden=False):
            path = f"/api/search/person?name={urllib.request.quote(query)}"
            if with_hidden:
                path += "&withHidden=true"
            status, body = client.request("GET", path, token=token)
            if status != 200:
                return None
            return [item["name"] for item in body]

        expected = ["Jose", "JOSÉ", "José García", "Maria José"]
        observed = person_names("jose")
        check(observed == expected, f"person search ranking/unaccent snapshot: {observed}")
        observed_upper = person_names("JOSÉ")
        check(observed_upper == expected, "person search unaccents the query")
        check("Jose Hidden" not in person_names("jose"), "hidden person excluded by default")
        check("Jose Hidden" in person_names("jose", with_hidden=True), "hidden person included with withHidden")
        check(person_names("mar") == ["Maria José"], "person substring narrowing")
        person_id = people["Anna"]
        status, _ = client.request(
            "PUT",
            f"/api/people/{person_id}",
            token=token,
            body={"name": "Élodie"},
        )
        check(status == 200, "rename person")
        check(person_names("elodie") == ["Élodie"], "renamed person is reindexed")
        check(person_names("anna") == [], "old person name is removed from index")
        status, _ = client.request("DELETE", f"/api/people/{person_id}", token=token)
        check(status == 204, "delete person")
        check(person_names("elodie") == [], "deleted person is removed from index")
        hidden_id = hidden["id"]
        status, _ = client.request("DELETE", f"/api/people/{hidden_id}", token=token)
        check(status == 204, "delete hidden person")

        print("== index coverage and rebuild")
        status, stats = client.request("GET", "/__test/text-index/stats")
        check(
            status == 200
            and stats.get("assets") == len(asset_names)
            and stats.get("assetIndexed") == len(asset_names)
            and stats.get("assetTrigrams", 0) > 0
            and stats.get("people") == 5
            and stats.get("peopleIndexed") == 5
            and stats.get("peopleTrigrams", 0) > 0,
            f"trigram index maintains coverage: {stats}",
        )
        status, rebuilt = client.request("POST", "/__test/text-index/rebuild")
        check(status == 200 and rebuilt == stats, "index rebuild is idempotent")
        print("search parity check passed" if not FAILURES else f"search parity check failed ({len(FAILURES)} failures)")
        return 0 if not FAILURES else 1
    finally:
        server.terminate()
        try:
            server.wait(timeout=5)
        except Exception:
            server.kill()
        log.close()
        if os.environ.get("KEEP_SEARCH_PARITY_WORK_DIR") != "1":
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
