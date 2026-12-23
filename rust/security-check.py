#!/usr/bin/env python3
import http.client
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPEC = json.loads((ROOT / "open-api/immich-openapi-specs.json").read_text())
DEFAULT_ID = "00000000-0000-4000-8000-000000000001"
FAILURES = []


def check(condition, message):
    if condition:
        print(f"  ok   {message}")
    else:
        print(f"  FAIL {message}")
        FAILURES.append(message)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Client:
    def __init__(self, base):
        self.base = base
        self.base_url = f"http://127.0.0.1:{base}"

    def request(self, method, path, token=None, body=None, headers=None, raw=False):
        url = path if path.startswith("http") else self.base_url + path
        data = None
        request_headers = dict(headers or {})
        if token:
            request_headers["Authorization"] = f"Bearer {token}"
        if body is not None:
            if isinstance(body, (bytes, bytearray)):
                data = bytes(body)
            else:
                data = json.dumps(body).encode()
                request_headers.setdefault("Content-Type", "application/json")
        req = urllib.request.Request(url, data=data, headers=request_headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=15) as response:
                payload = response.read()
                status = response.status
                response_headers = dict(response.headers.items())
        except urllib.error.HTTPError as error:
            payload = error.read()
            status = error.code
            response_headers = dict(error.headers.items())
        if raw:
            return status, payload, response_headers
        try:
            parsed = json.loads(payload.decode()) if payload else None
        except Exception:
            parsed = payload.decode(errors="replace")
        return status, parsed, response_headers


def substitute_path(path):
    def replace(match):
        name = match.group(1)
        if name == "filename":
            return "missing.sqlite3"
        if name in ("key", "slug"):
            return "unknown"
        return DEFAULT_ID

    path = re.sub(r"\{([^}]+)\}", replace, path)
    if not path.startswith("/api/") and path != "/api":
        path = "/api" + path
    return path


def main():
    binary_arg = None
    args = sys.argv[1:]
    if len(args) >= 2 and args[0] == "--binary":
        binary_arg = args[1]
        args = args[2:]
    binary = Path(binary_arg or os.environ.get("IMMICH_SERVER_BIN", ROOT / "rust/target/debug/immich-server")).resolve()
    if not binary.exists():
        print(f"Server binary not found: {binary}", file=sys.stderr)
        return 2
    port = free_port()
    workdir = Path(tempfile.mkdtemp(prefix="immich-security-"))
    media = workdir / "media"
    media.mkdir()
    env = os.environ.copy()
    env.update(
        {
            "IMMICH_HOST": "127.0.0.1",
            "IMMICH_PORT": str(port),
            "IMMICH_DATABASE_PATH": str(workdir / "immich.db"),
            "IMMICH_MEDIA_LOCATION": str(media),
            "IMMICH_ENV": "production",
            "IMMICH_CONFIG_MACHINE_LEARNING_ENABLED": "false",
            "IMMICH_GEODATA_DIR": str(ROOT / "rust/geodata"),
        }
    )
    server = subprocess.Popen([str(binary)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    client = Client(port)
    try:
        for _ in range(100):
            try:
                status, _, _ = client.request("GET", "/api/server/ping")
                if status == 200:
                    break
            except Exception:
                pass
            time.sleep(0.1)
        else:
            raise RuntimeError("server did not start")

        print("== health, metrics, and security headers")
        status, body, headers = client.request("GET", "/healthz", raw=True)
        headers = {key.lower(): value for key, value in headers.items()}
        check(status == 200 and b'"ok"' in body, "healthz returns 200")
        status, body, headers = client.request("GET", "/readyz", raw=True)
        check(status == 200 and b'"database":true' in body, "readyz reports database ready")
        status, body, headers = client.request("GET", "/metrics", raw=True)
        text = body.decode()
        check(status == 200, "metrics returns 200")
        check("immich_http_requests_total" in text and "immich_jobs" in text, "metrics expose request and job series")
        check(headers.get("x-content-type-options") == "nosniff", "X-Content-Type-Options header")
        check(headers.get("x-frame-options") == "DENY", "X-Frame-Options header")
        check(headers.get("referrer-policy") == "no-referrer", "Referrer-Policy header")

        print("== bootstrap and authorization")
        status, _, _ = client.request(
            "POST",
            "/api/auth/admin-sign-up",
            body={"email": "admin@immich.cloud", "password": "password", "name": "Immich Admin"},
        )
        check(status in (200, 201), "admin signup")
        status, login, _ = client.request(
            "POST", "/api/auth/login", body={"email": "admin@immich.cloud", "password": "password"}
        )
        check(status == 201 and login and login.get("accessToken"), "admin login")
        admin_token = login["accessToken"]
        status, user, _ = client.request(
            "POST",
            "/api/admin/users",
            token=admin_token,
            body={
                "email": "user@immich.cloud",
                "password": "password",
                "name": "Normal User",
                "shouldChangePassword": False,
            },
        )
        check(status == 201, "admin creates normal user")
        status, user_login, _ = client.request(
            "POST", "/api/auth/login", body={"email": "user@immich.cloud", "password": "password"}
        )
        check(status == 201 and user_login and user_login.get("accessToken"), "normal user login")
        user_token = user_login["accessToken"]
        status, _, _ = client.request("GET", "/api/admin/users", token=user_token)
        check(status == 403, "non-admin receives 403 on admin endpoint")
        status, _, _ = client.request("GET", "/api/admin/users", token=admin_token)
        check(status == 200, "admin receives 200 on admin endpoint")
        status, _, _ = client.request("GET", "/api/admin/users")
        check(status == 401, "unauthenticated admin request receives 401")

        print("== API key scope, rotation, deletion, and session revocation")
        status, key_response, _ = client.request(
            "POST",
            "/api/api-keys",
            token=admin_token,
            body={"name": "security-check", "permissions": ["asset.read"]},
        )
        check(status == 201 and key_response and key_response.get("secret"), "create scoped API key")
        key_secret = key_response["secret"]
        key_id = key_response["apiKey"]["id"]
        key_headers = {"x-api-key": key_secret}
        status, _, _ = client.request("GET", "/api/server/about", headers=key_headers)
        check(status == 403, "API key missing permission receives 403")
        status, _, _ = client.request("GET", "/api/server/about", token=admin_token)
        check(status == 200, "admin session has server.about permission")
        status, rotated, _ = client.request("POST", f"/api/api-keys/{key_id}/rotate", token=admin_token)
        check(status == 200 and rotated and rotated.get("secret"), "rotate API key")
        new_secret = rotated["secret"] if rotated and rotated.get("secret") else ""
        status, _, _ = client.request("GET", "/api/server/about", headers=key_headers)
        check(status == 401, "rotated API key invalidates old secret")
        status, _, _ = client.request("GET", "/api/server/about", headers={"x-api-key": new_secret})
        check(status == 403, "rotated API key keeps restricted permissions")
        status, _, _ = client.request("DELETE", f"/api/api-keys/{key_id}", token=admin_token)
        check(status == 204, "delete API key")
        status, _, _ = client.request("GET", "/api/server/about", headers={"x-api-key": new_secret})
        check(status == 401, "deleted API key is rejected")
        status, extra_login, _ = client.request(
            "POST", "/api/auth/login", body={"email": "admin@immich.cloud", "password": "password"}
        )
        extra_token = extra_login["accessToken"]
        status, _, _ = client.request("POST", "/api/auth/logout", token=extra_token)
        check(status == 200, "logout succeeds")
        status, _, _ = client.request("GET", "/api/users/me", token=extra_token)
        check(status == 401, "logged-out session token is rejected")

        print("== path traversal protections")
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        connection.request("GET", "/..%2f..%2f..%2fetc/passwd")
        response = connection.getresponse()
        body = response.read()
        connection.close()
        check(b"root:x:" not in body, "SPA fallback does not expose arbitrary files")
        status, body, _ = client.request(
            "GET", "/api/admin/database-backups/..%2f..%2fetc%2fpasswd", token=admin_token, raw=True
        )
        check(status in (400, 404) and b"root:x:" not in body, "backup download rejects path traversal")

        print("== OpenAPI protected route matrix")
        matrix_failures = []
        for path, operations in SPEC["paths"].items():
            for method, operation in operations.items():
                if method not in ("get", "post", "put", "patch", "delete"):
                    continue
                if not operation.get("security"):
                    continue
                actual_path = substitute_path(path)
                body = {} if method in ("post", "put", "patch", "delete") else None
                try:
                    status, _, _ = client.request(method.upper(), actual_path, body=body)
                except Exception as error:
                    matrix_failures.append((method, path, str(error)))
                    continue
                if status not in (401, 403):
                    matrix_failures.append((method, path, status))
        check(not matrix_failures, f"all {sum(1 for ops in SPEC['paths'].values() for op in ops.values() if isinstance(op, dict) and op.get('security'))} protected spec routes reject unauthenticated requests")
        for failure in matrix_failures[:20]:
            print(f"       unprotected: {failure}")

        print("== OpenAPI admin-only route matrix for normal users")
        admin_failures = []
        for path, operations in SPEC["paths"].items():
            for method, operation in operations.items():
                if method not in ("get", "post", "put", "patch", "delete"):
                    continue
                if not operation.get("x-immich-admin-only"):
                    continue
                actual_path = substitute_path(path)
                if "upload" in path:
                    continue
                body = {} if method in ("post", "put", "patch", "delete") else None
                status, _, _ = client.request(method.upper(), actual_path, token=user_token, body=body)
                if status not in (401, 403):
                    admin_failures.append((method, path, status))
        check(not admin_failures, "admin-only spec routes reject non-admin users")
        for failure in admin_failures[:20]:
            print(f"       non-admin allowed: {failure}")

        print("security check passed" if not FAILURES else f"security check failed ({len(FAILURES)} failures)")
        return 0 if not FAILURES else 1
    finally:
        server.terminate()
        try:
            server.wait(timeout=5)
        except Exception:
            server.kill()
        shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
