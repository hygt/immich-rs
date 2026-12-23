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
TEST_ASSETS = ROOT / "e2e/test-assets"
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

    def request(self, method, path, token=None, body=None, headers=None, timeout=60):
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
        try:
            parsed = json.loads(payload.decode()) if payload else None
        except Exception:
            parsed = payload.decode(errors="replace")
        return status, parsed


def upload(client, token, relative_path, created=None):
    path = TEST_ASSETS / relative_path
    content = path.read_bytes()
    filename = path.name
    boundary = "----metadata-parity-" + uuid.uuid4().hex
    created_value = created or "2024-06-01T12:00:00.000Z"
    parts = []
    for name, value in [
        ("fileCreatedAt", created_value),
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


def wait_queues(client, token, timeout=60):
    deadline = time.time() + timeout
    while time.time() < deadline:
        status, body = client.request("GET", "/api/jobs", token=token)
        if status == 200 and isinstance(body, dict):
            active = sum(q.get("jobCounts", {}).get("active", 0) for q in body.values())
            waiting = sum(q.get("jobCounts", {}).get("waiting", 0) for q in body.values())
            if active == 0 and waiting == 0:
                return True
        time.sleep(0.15)
    return False


def assert_subset(actual, expected, path, failures):
    if isinstance(expected, dict):
        if not isinstance(actual, dict):
            failures.append(f"{path}: expected object, got {actual!r}")
            return
        for key, value in expected.items():
            assert_subset(actual.get(key), value, f"{path}.{key}", failures)
        return
    if isinstance(expected, float):
        if not isinstance(actual, (int, float)) or abs(actual - expected) > 1e-4:
            failures.append(f"{path}: expected {expected!r}, got {actual!r}")
        return
    if actual != expected:
        failures.append(f"{path}: expected {expected!r}, got {actual!r}")


CASES = [
    (
        "formats/avif/8bit-sRGB.avif",
        {
            "type": "IMAGE",
            "originalFileName": "8bit-sRGB.avif",
            "exifInfo": {
                "description": "",
                "exifImageHeight": 1080,
                "exifImageWidth": 1617,
                "fileSizeInByte": 862424,
            },
        },
    ),
    (
        "formats/jxl/8bit-sRGB.jxl",
        {
            "type": "IMAGE",
            "originalFileName": "8bit-sRGB.jxl",
            "exifInfo": {
                "description": "",
                "exifImageHeight": 1080,
                "exifImageWidth": 1440,
                "fileSizeInByte": 1780777,
            },
        },
    ),
    (
        "formats/heic/IMG_2682.heic",
        {
            "type": "IMAGE",
            "originalFileName": "IMG_2682.heic",
            "exifInfo": {
                "dateTimeOriginal": "2019-03-21T16:04:22.348+00:00",
                "exifImageWidth": 4032,
                "exifImageHeight": 3024,
                "latitude": 41.2203,
                "longitude": -96.071625,
                "make": "Apple",
                "model": "iPhone 7",
                "lensModel": "iPhone 7 back camera 3.99mm f/1.8",
                "fileSizeInByte": 880703,
                "exposureTime": "1/887",
                "iso": 20,
                "focalLength": 3.99,
                "fNumber": 1.8,
                "timeZone": "America/Chicago",
            },
        },
    ),
    (
        "formats/jpg/el_torcal_rocks.jpg",
        {
            "type": "IMAGE",
            "originalFileName": "el_torcal_rocks.jpg",
            "exifInfo": {
                "dateTimeOriginal": "2012-08-05T11:39:59+00:00",
                "exifImageWidth": 512,
                "exifImageHeight": 341,
                "focalLength": 75,
                "iso": 200,
                "fNumber": 11,
                "exposureTime": "1/160",
                "fileSizeInByte": 53493,
                "make": "SONY",
                "model": "DSLR-A550",
                "description": "SONY DSC",
            },
        },
    ),
    (
        "formats/raw/Nikon/D80/glarus.nef",
        {
            "type": "IMAGE",
            "originalFileName": "glarus.nef",
            "exifInfo": {
                "make": "NIKON CORPORATION",
                "model": "NIKON D80",
                "exposureTime": "1/200",
                "fNumber": 10,
                "focalLength": 18,
                "iso": 100,
                "fileSizeInByte": 9057784,
                "dateTimeOriginal": "2010-07-20T17:27:12+00:00",
                "orientation": "1",
            },
        },
    ),
    (
        "formats/raw/Nikon/D700/philadelphia.nef",
        {
            "type": "IMAGE",
            "originalFileName": "philadelphia.nef",
            "exifInfo": {
                "make": "NIKON CORPORATION",
                "model": "NIKON D700",
                "exposureTime": "1/400",
                "fNumber": 11,
                "focalLength": 85,
                "iso": 200,
                "fileSizeInByte": 15856335,
                "dateTimeOriginal": "2016-09-22T21:10:29.06+00:00",
                "orientation": "1",
                "timeZone": "UTC-4",
            },
        },
    ),
    (
        "formats/raw/Panasonic/DMC-GH4/4_3.rw2",
        {
            "type": "IMAGE",
            "originalFileName": "4_3.rw2",
            "exifInfo": {
                "make": "Panasonic",
                "model": "DMC-GH4",
                "exifImageHeight": 3472,
                "exifImageWidth": 4624,
                "exposureTime": "1/100",
                "fNumber": 3.2,
                "focalLength": 35,
                "iso": 400,
                "fileSizeInByte": 19587072,
                "dateTimeOriginal": "2018-05-10T08:42:37.842+00:00",
                "orientation": "1",
            },
        },
    ),
    (
        "formats/raw/Sony/ILCE-6300/12bit-compressed-(3_2).arw",
        {
            "type": "IMAGE",
            "originalFileName": "12bit-compressed-(3_2).arw",
            "exifInfo": {
                "make": "SONY",
                "model": "ILCE-6300",
                "exifImageHeight": 4024,
                "exifImageWidth": 6024,
                "exposureTime": "1/320",
                "fNumber": 8,
                "focalLength": 97,
                "iso": 100,
                "lensModel": "Sony E PZ 18-105mm F4 G OSS",
                "fileSizeInByte": 25001984,
                "dateTimeOriginal": "2016-09-27T10:51:44+00:00",
                "orientation": "1",
            },
        },
    ),
    (
        "formats/raw/Sony/ILCE-7M2/14bit-uncompressed-(3_2).arw",
        {
            "type": "IMAGE",
            "originalFileName": "14bit-uncompressed-(3_2).arw",
            "exifInfo": {
                "make": "SONY",
                "model": "ILCE-7M2",
                "exifImageHeight": 4024,
                "exifImageWidth": 6024,
                "exposureTime": "1.3",
                "fNumber": 22,
                "focalLength": 25,
                "iso": 100,
                "lensModel": "Zeiss Batis 25mm F2",
                "fileSizeInByte": 49512448,
                "dateTimeOriginal": "2016-01-08T14:08:01+00:00",
                "orientation": "1",
            },
        },
    ),
    (
        "formats/raw/Canon/PowerShot_G12.CR2",
        {
            "type": "IMAGE",
            "originalFileName": "PowerShot_G12.CR2",
            "exifInfo": {
                "make": "Canon",
                "model": "Canon PowerShot G12",
                "exifImageHeight": 2760,
                "exifImageWidth": 3684,
                "exposureTime": "1/1000",
                "fNumber": 4,
                "focalLength": 18.098,
                "iso": 80,
                "lensModel": None,
                "fileSizeInByte": 11113617,
                "dateTimeOriginal": "2015-12-27T09:55:40+00:00",
                "latitude": None,
                "longitude": None,
                "orientation": "1",
            },
        },
    ),
    (
        "formats/raw/Fujifilm/X100V_compressed.RAF",
        {
            "type": "IMAGE",
            "originalFileName": "X100V_compressed.RAF",
            "exifInfo": {
                "make": "FUJIFILM",
                "model": "X100V",
                "exifImageHeight": 4170,
                "exifImageWidth": 6246,
                "exposureTime": "1/4000",
                "fNumber": 16,
                "focalLength": 23,
                "iso": 160,
                "lensModel": None,
                "fileSizeInByte": 13551312,
                "dateTimeOriginal": "2024-10-12T21:01:01+00:00",
                "latitude": None,
                "longitude": None,
                "orientation": "6",
            },
        },
    ),
    (
        "formats/raw/Ricoh/GR3/Ricoh_GR3-450.DNG",
        {
            "type": "IMAGE",
            "originalFileName": "Ricoh_GR3-450.DNG",
            "exifInfo": {
                "dateTimeOriginal": "2024-06-08T13:48:39+00:00",
                "exifImageHeight": 4024,
                "exifImageWidth": 6020,
                "exposureTime": "1/400",
                "fNumber": 5,
                "fileSizeInByte": 31175472,
                "focalLength": 18.3,
                "iso": 100,
                "latitude": 36.61324,
                "lensModel": "18.3mm F2.8",
                "longitude": -121.89785,
                "make": "RICOH IMAGING COMPANY, LTD.",
                "model": "RICOH GR III",
                "orientation": "1",
            },
        },
    ),
    (
        "metadata/dates/date-priority-test.jpg",
        {
            "exifInfo": {
                "timeZone": None,
                "dateTimeOriginal": "2023-02-02T02:00:00+00:00",
            },
            "localDateTime": "2023-02-02T02:00:00.000Z",
        },
    ),
    (
        "metadata/dates/gps-datetime.jpg",
        {
            "exifInfo": {
                "timeZone": "America/Los_Angeles",
                "dateTimeOriginal": "2023-11-15T12:30:00+00:00",
            },
            "localDateTime": "2023-11-15T04:30:00.000Z",
        },
    ),
    (
        "metadata/gps-position/empty_gps.jpg",
        {
            "exifInfo": {
                "latitude": None,
                "longitude": None,
            },
        },
    ),
    (
        "metadata/gps-position/thompson-springs.jpg",
        {
            "exifInfo": {
                "latitude": 39.115,
                "longitude": -108.400968,
                "city": "Palisade",
                "state": "Colorado",
                "country": "United States",
            },
        },
    ),
    (
        "metadata/dates/datetimeoriginal-gps.jpg",
        {
            "exifInfo": {
                "latitude": 39.0,
                "longitude": -108.0,
                "country": "United States",
            },
        },
    ),
]


def main():
    if not SERVER_BIN.exists():
        print(f"Server binary not found: {SERVER_BIN}", file=sys.stderr)
        return 2
    if not TEST_ASSETS.exists():
        print(f"Test assets not found: {TEST_ASSETS}", file=sys.stderr)
        return 2
    port = free_port()
    work = Path(tempfile.mkdtemp(prefix="immich-metadata-parity-"))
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
            body={"email": "metadata-parity@immich.local", "password": "password", "name": "Metadata Parity"},
        )
        check(status in (200, 201), "admin signup")
        status, login = client.request(
            "POST",
            "/api/auth/login",
            body={"email": "metadata-parity@immich.local", "password": "password"},
        )
        token = login.get("accessToken") if isinstance(login, dict) else None
        if not check(status == 201 and bool(token), "admin login"):
            return 1
        for relative, expected in CASES:
            status, body = upload(client, token, relative)
            if not check(status in (200, 201), f"upload {relative}"):
                continue
            wait_queues(client, token)
            status, asset = client.request("GET", f"/api/assets/{body['id']}", token=token)
            if not check(status == 200, f"fetch {relative}"):
                continue
            failures = []
            assert_subset(asset, expected, relative, failures)
            if failures:
                check(False, f"metadata parity {relative}: {'; '.join(failures[:4])}")
            else:
                check(True, f"metadata parity {relative}")
        print("metadata parity check passed" if not FAILURES else f"metadata parity check failed ({len(FAILURES)} failures)")
        return 0 if not FAILURES else 1
    finally:
        server.terminate()
        try:
            server.wait(timeout=5)
        except Exception:
            server.kill()
        log.close()
        if os.environ.get("KEEP_METADATA_PARITY_WORK_DIR") != "1":
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
