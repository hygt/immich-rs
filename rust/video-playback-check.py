#!/usr/bin/env python3
import hashlib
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
TEST_ASSETS = ROOT / "e2e/test-assets/videos"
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


class Client:
    def __init__(self, base):
        self.base_url = f"http://127.0.0.1:{base}"

    def request(self, method, path, token=None, body=None, headers=None, raw=False, timeout=120):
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
                response_headers = dict(response.headers.items())
        except urllib.error.HTTPError as error:
            payload = error.read()
            status = error.code
            response_headers = dict(error.headers.items())
        if raw:
            return status, payload, {key.lower(): value for key, value in response_headers.items()}
        try:
            parsed = json.loads(payload.decode()) if payload else None
        except Exception:
            parsed = payload.decode(errors="replace")
        return status, parsed


def upload(client, token, path):
    content = path.read_bytes()
    filename = path.name
    boundary = "----video-playback-" + uuid.uuid4().hex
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
            f'--{boundary}\r\nContent-Disposition: form-data; name="assetData"; filename="{filename}"\r\n'
            "Content-Type: application/octet-stream\r\n\r\n"
        ).encode()
        + content
        + b"\r\n"
    )
    parts.append(f"--{boundary}--\r\n".encode())
    return client.request(
        "POST",
        "/api/assets",
        token=token,
        body=b"".join(parts),
        headers={"Content-Type": f"multipart/form-data; boundary={boundary}"},
    )


def probe_codec(path):
    if not shutil.which("ffprobe"):
        return None
    result = subprocess.run(
        [
            "ffprobe",
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            str(path),
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    return result.stdout.strip() or None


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
    videos = sorted(path for path in TEST_ASSETS.iterdir() if path.suffix.lower() in {".mp4", ".mov"})
    if not videos:
        print(f"No test videos found in {TEST_ASSETS}", file=sys.stderr)
        return 2
    port = free_port()
    work = Path(tempfile.mkdtemp(prefix="immich-video-playback-"))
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
            body={"email": "video@immich.local", "password": "password", "name": "Video"},
        )
        check(status in (200, 201), "admin signup")
        status, login = client.request(
            "POST",
            "/api/auth/login",
            body={"email": "video@immich.local", "password": "password"},
        )
        token = login.get("accessToken") if isinstance(login, dict) else None
        if not check(status == 201 and bool(token), "admin login"):
            return 1
        status, public_config = client.request("GET", "/api/public/config")
        check(
            status == 200
            and public_config.get("ffmpeg", {}).get("realtime", {}).get("enabled") is False,
            "public config disables HLS/realtime transcoding so web uses original/playback endpoints",
        )
        for path in videos:
            codec = probe_codec(path)
            status, created = upload(client, token, path)
            if not check(status in (200, 201), f"upload {path.name} ({codec or 'unknown codec'})"):
                continue
            wait_queues(client, token)
            asset_id = created["id"]
            content = path.read_bytes()
            status, payload, headers = client.request(
                "GET",
                f"/api/assets/{asset_id}/video/playback",
                token=token,
                headers={"Range": "bytes=0-255"},
                raw=True,
            )
            check(
                status == 206
                and payload == content[:256]
                and headers.get("content-range") == f"bytes 0-255/{len(content)}"
                and headers.get("accept-ranges") == "bytes",
                f"{path.name} playback supports byte ranges with original bytes",
            )
            status, payload, _ = client.request("GET", f"/api/assets/{asset_id}/original", token=token, raw=True)
            check(
                status == 200 and hashlib.sha1(payload).hexdigest() == hashlib.sha1(content).hexdigest(),
                f"{path.name} original endpoint serves original bytes",
            )
            status, hls = client.request("GET", f"/api/assets/{asset_id}/video/stream/main.m3u8", token=token)
            check(
                status == 404 and isinstance(hls, dict) and "transcoding" in str(hls).lower(),
                f"{path.name} HLS/transcoded playback is intentionally unavailable",
            )
            print(f"       {path.name}: codec={codec or 'unknown'} bytes={len(content)}")
        print("video playback check passed" if not FAILURES else f"video playback check failed ({len(FAILURES)} failures)")
        return 0 if not FAILURES else 1
    finally:
        server.terminate()
        try:
            server.wait(timeout=5)
        except Exception:
            server.kill()
        log.close()
        if os.environ.get("KEEP_VIDEO_CHECK_WORK_DIR") != "1":
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
