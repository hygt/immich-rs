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
SPEC_PATH = ROOT / "open-api/immich-openapi-specs.json"
TEST_ASSET = ROOT / "e2e/test-assets/metadata/gps-position/thompson-springs.jpg"
DEFAULT_BIN = RUST / "target/release/immich-server"
if not DEFAULT_BIN.exists():
    DEFAULT_BIN = RUST / "target/debug/immich-server"
SERVER_BIN = Path(os.environ.get("IMMICH_SERVER_BIN", DEFAULT_BIN))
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


def resolve_pointer(root, reference):
    if not reference.startswith("#/"):
        return None
    current = root
    for part in reference[2:].split("/"):
        key = part.replace("~1", "/").replace("~0", "~")
        if not isinstance(current, dict) or key not in current:
            return None
        current = current[key]
    return current


class SchemaValidator:
    def __init__(self, spec):
        self.spec = spec

    def validate(self, value, schema, path="$"):
        errors = []
        self._validate(value, schema, path, errors)
        return errors

    def _resolve(self, schema):
        seen = 0
        while isinstance(schema, dict) and "$ref" in schema and seen < 32:
            resolved = resolve_pointer(self.spec, schema["$ref"])
            if resolved is None:
                return None
            schema = resolved
            seen += 1
        return schema

    def _validate(self, value, schema, path, errors):
        schema = self._resolve(schema)
        if schema is None or schema is True:
            return
        if schema is False:
            errors.append(f"{path}: schema is false")
            return
        if not isinstance(schema, dict):
            return
        if schema.get("nullable") is True and value is None:
            return
        if "allOf" in schema:
            for item in schema["allOf"]:
                self._validate(value, item, path, errors)
        if "anyOf" in schema:
            matched = False
            for item in schema["anyOf"]:
                trial = []
                self._validate(value, item, path, trial)
                if not trial:
                    matched = True
                    break
            if not matched:
                errors.append(f"{path}: does not match anyOf")
        if "oneOf" in schema:
            matches = 0
            for item in schema["oneOf"]:
                trial = []
                self._validate(value, item, path, trial)
                if not trial:
                    matches += 1
            if matches != 1:
                errors.append(f"{path}: matches {matches} oneOf branches")
        if "const" in schema and value != schema["const"]:
            errors.append(f"{path}: expected const {schema['const']!r}, got {value!r}")
        if "enum" in schema and value not in schema["enum"]:
            errors.append(f"{path}: {value!r} not in enum")
        expected_type = schema.get("type")
        if expected_type is not None:
            types = expected_type if isinstance(expected_type, list) else [expected_type]
            if not any(self._type_matches(value, item) for item in types):
                errors.append(f"{path}: expected type {expected_type}, got {type(value).__name__}")
                return
        if isinstance(value, dict):
            properties = schema.get("properties", {})
            for required in schema.get("required", []):
                if required not in value:
                    errors.append(f"{path}: missing required property {required}")
            for key, item in value.items():
                if key in properties:
                    self._validate(item, properties[key], f"{path}.{key}", errors)
                elif isinstance(schema.get("additionalProperties"), dict):
                    self._validate(
                        item,
                        schema["additionalProperties"],
                        f"{path}.{key}",
                        errors,
                    )
                elif schema.get("additionalProperties") is False:
                    errors.append(f"{path}: unexpected property {key}")
        if isinstance(value, list):
            items_schema = schema.get("items")
            if isinstance(items_schema, dict):
                for index, item in enumerate(value):
                    self._validate(item, items_schema, f"{path}[{index}]", errors)
        if isinstance(value, str) and schema.get("format") == "date-time":
            try:
                normalized = value.replace("Z", "+00:00")
                from datetime import datetime

                datetime.fromisoformat(normalized)
            except Exception:
                errors.append(f"{path}: invalid date-time {value!r}")

    @staticmethod
    def _type_matches(value, expected):
        if expected == "null":
            return value is None
        if expected == "boolean":
            return isinstance(value, bool)
        if expected == "integer":
            return isinstance(value, int) and not isinstance(value, bool)
        if expected == "number":
            return isinstance(value, (int, float)) and not isinstance(value, bool)
        if expected == "string":
            return isinstance(value, str)
        if expected == "array":
            return isinstance(value, list)
        if expected == "object":
            return isinstance(value, dict)
        return True


class Client:
    def __init__(self, base):
        self.base_url = f"http://127.0.0.1:{base}"

    def request(self, method, path, token=None, body=None, headers=None, timeout=60):
        data = body
        request_headers = dict(headers or {})
        if token:
            request_headers["Authorization"] = f"Bearer {token}"
        if isinstance(body, dict):
            data = json.dumps(body).encode()
            request_headers.setdefault("Content-Type", "application/json")
        req = urllib.request.Request(
            self.base_url + "/api" + path,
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
        try:
            parsed = json.loads(payload.decode()) if payload else None
        except Exception:
            parsed = payload.decode(errors="replace")
        return status, parsed


def upload(client, token, path):
    content = path.read_bytes()
    boundary = "----contract-runtime-" + uuid.uuid4().hex
    parts = []
    for name, value in [
        ("fileCreatedAt", "2024-06-01T12:00:00.000Z"),
        ("fileModifiedAt", "2024-06-01T12:00:00.000Z"),
    ]:
        parts.append(
            f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"\r\n\r\n{value}\r\n'.encode()
        )
    parts.append(
        (
            f'--{boundary}\r\nContent-Disposition: form-data; name="assetData"; filename="{path.name}"\r\n'
            "Content-Type: image/jpeg\r\n\r\n"
        ).encode()
        + content
        + b"\r\n"
    )
    parts.append(f"--{boundary}--\r\n".encode())
    return client.request(
        "POST",
        "/assets",
        token=token,
        body=b"".join(parts),
        headers={"Content-Type": f"multipart/form-data; boundary={boundary}"},
    )


def wait_queues(client, token, timeout=45):
    deadline = time.time() + timeout
    while time.time() < deadline:
        status, body = client.request("GET", "/jobs", token=token)
        if status == 200 and isinstance(body, dict):
            active = sum(q.get("jobCounts", {}).get("active", 0) for q in body.values())
            waiting = sum(q.get("jobCounts", {}).get("waiting", 0) for q in body.values())
            if active == 0 and waiting == 0:
                return True
        time.sleep(0.1)
    return False


def main():
    spec = json.loads(SPEC_PATH.read_text())
    validator = SchemaValidator(spec)
    if not SERVER_BIN.exists():
        print(f"Server binary not found: {SERVER_BIN}", file=sys.stderr)
        return 2
    if not TEST_ASSET.exists():
        print(f"Asset not found: {TEST_ASSET}", file=sys.stderr)
        return 2
    port = free_port()
    work = Path(tempfile.mkdtemp(prefix="immich-contract-runtime-"))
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
    log = open(work / "server.log", "w")
    server = subprocess.Popen([str(SERVER_BIN)], env=env, stdout=log, stderr=subprocess.STDOUT)
    client = Client(port)
    try:
        for _ in range(100):
            try:
                status, _ = client.request("GET", "/server/ping", timeout=2)
                if status == 200:
                    break
            except Exception:
                pass
            time.sleep(0.1)
        else:
            raise RuntimeError("server did not start")

        def validate_call(method, spec_path, actual_path=None, body=None, token=None, label=None):
            operation = spec["paths"].get(spec_path, {}).get(method.lower())
            if operation is None:
                check(False, f"spec operation missing for {method} {spec_path}")
                return None
            actual_path = actual_path or spec_path
            status, parsed = client.request(method, actual_path, token=token, body=body)
            status_key = str(status)
            ok = check(
                status_key in operation.get("responses", {}),
                f"{label or method + ' ' + spec_path}: status {status} is documented",
            )
            response = operation.get("responses", {}).get(status_key, {})
            content = response.get("content", {})
            json_content = content.get("application/json") if isinstance(content, dict) else None
            schema = json_content.get("schema") if isinstance(json_content, dict) else None
            if isinstance(schema, dict):
                errors = validator.validate(parsed, schema)
                ok = check(
                    not errors,
                    f"{label or method + ' ' + spec_path}: response schema matches ({len(errors)} errors)",
                )
                if errors:
                    for error in errors[:6]:
                        print(f"       {error}")
            elif status_key == "204":
                ok = check(parsed is None, f"{label or method + ' ' + spec_path}: 204 has empty body")
            return status, parsed

        status, _ = client.request(
            "POST",
            "/auth/admin-sign-up",
            body={"email": "contract@immich.local", "password": "password", "name": "Contract Admin"},
        )
        check(status in (200, 201), "admin signup")
        status, login = client.request(
            "POST",
            "/auth/login",
            body={"email": "contract@immich.local", "password": "password"},
        )
        token = login.get("accessToken") if isinstance(login, dict) else None
        if not check(status == 201 and bool(token), "admin login"):
            return 1
        validate_call("POST", "/auth/login", body={"email": "contract@immich.local", "password": "password"})

        status, asset = upload(client, token, TEST_ASSET)
        if not check(status in (200, 201) and asset and asset.get("id"), "upload fixture asset"):
            return 1
        asset_id = asset["id"]
        wait_queues(client, token)
        validate_call("GET", "/assets/{id}", f"/assets/{asset_id}", token=token)
        validate_call("GET", "/assets/{id}/metadata", f"/assets/{asset_id}/metadata", token=token)
        validate_call("GET", "/assets/{id}/edits", f"/assets/{asset_id}/edits", token=token)
        validate_call("POST", "/search/metadata", body={"size": 10, "page": 1}, token=token)
        validate_call("GET", "/assets/statistics", "/assets/statistics", token=token)

        status, album = validate_call(
            "POST",
            "/albums",
            body={"albumName": "Contract Album", "assetIds": [asset_id]},
            token=token,
        )
        album_id = album.get("id") if isinstance(album, dict) else None
        if album_id:
            validate_call("GET", "/albums/{id}", f"/albums/{album_id}", token=token)
        validate_call("GET", "/albums", "/albums", token=token)
        validate_call("GET", "/albums/statistics", "/albums/statistics", token=token)
        validate_call("POST", "/tags", body={"name": "contract-tag"}, token=token)
        validate_call("GET", "/tags", token=token)
        status, person = validate_call(
            "POST",
            "/people",
            body={"name": "Contract Person"},
            token=token,
        )
        person_id = person.get("id") if isinstance(person, dict) else None
        if person_id:
            validate_call("GET", "/people/{id}", f"/people/{person_id}", token=token)
        validate_call("GET", "/people", token=token)
        validate_call(
            "POST",
            "/api-keys",
            body={"name": "contract-key", "permissions": ["asset.read"]},
            token=token,
        )
        validate_call("GET", "/api-keys", token=token)
        validate_call("GET", "/partners", token=token)
        validate_call("GET", "/stacks", token=token)
        validate_call("GET", "/sessions", token=token)
        validate_call("GET", "/notifications", token=token)

        validate_call("GET", "/server/ping")
        validate_call("GET", "/server/version")
        validate_call("GET", "/server/version-history")
        validate_call("GET", "/server/features")
        validate_call("GET", "/server/config")
        validate_call("GET", "/server/about", token=token)
        validate_call("GET", "/server/storage", token=token)
        validate_call("GET", "/server/statistics", token=token)
        validate_call("GET", "/server/media-types", token=token)
        validate_call("GET", "/server/apk-links", token=token)
        validate_call("GET", "/server/license", token=token)
        validate_call("GET", "/public/config")
        validate_call("GET", "/users/me", token=token)
        validate_call("GET", "/config", token=token)
        validate_call("GET", "/config/defaults", token=token)
        validate_call("GET", "/system-config", token=token)
        validate_call("GET", "/system-config/defaults", token=token)
        validate_call("GET", "/admin/users", token=token)
        validate_call("GET", "/admin/config", token=token)
        validate_call("GET", "/admin/config/defaults", token=token)
        validate_call("GET", "/jobs", token=token)
        validate_call("GET", "/queues", token=token)
        validate_call("GET", "/timeline/buckets", token=token)
        validate_call("GET", "/map/markers", token=token)
        validate_call(
            "GET",
            "/map/reverse-geocode",
            "/map/reverse-geocode?lat=39.115&lon=-108.400968",
            token=token,
        )
        validate_call(
            "GET",
            "/search/suggestions",
            "/search/suggestions?type=city",
            token=token,
        )
        validate_call(
            "GET",
            "/search/places",
            "/search/places?name=Palisade",
            token=token,
        )
        validate_call(
            "POST",
            "/search/metadata",
            body={"size": 10, "page": 1},
            token=token,
        )
        validate_call(
            "POST",
            "/search/statistics",
            body={"size": 10, "page": 1},
            token=token,
        )
        validate_call(
            "GET",
            "/search/person",
            "/search/person?name=Contract",
            token=token,
        )
        validate_call("GET", "/admin/database-backups", token=token)
        print(
            "runtime contract check passed"
            if not FAILURES
            else f"runtime contract check failed ({len(FAILURES)} failures)"
        )
        return 0 if not FAILURES else 1
    finally:
        server.terminate()
        try:
            server.wait(timeout=5)
        except Exception:
            server.kill()
        log.close()
        if os.environ.get("KEEP_CONTRACT_RUNTIME_WORK_DIR") != "1":
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
