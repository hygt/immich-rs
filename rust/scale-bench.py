#!/usr/bin/env python3
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RUST = ROOT / "rust"
DEFAULT_BIN = RUST / "target/release/immich-server"
if not DEFAULT_BIN.exists():
    DEFAULT_BIN = RUST / "target/debug/immich-server"
SERVER_BIN = Path(os.environ.get("IMMICH_SERVER_BIN", DEFAULT_BIN))
DEFAULT_LOADTEST = RUST / "target/release/immich-loadtest"
if not DEFAULT_LOADTEST.exists():
    DEFAULT_LOADTEST = RUST / "target/debug/immich-loadtest"
LOADTEST_BIN = Path(os.environ.get("IMMICH_LOADTEST_BIN", DEFAULT_LOADTEST))
ASSET_FILE = Path(os.environ.get("SCALE_BENCH_ASSET", ROOT / "e2e/test-assets/albums/nature/silver_fir.jpg"))
UPLOAD_ASSETS = int(os.environ.get("SCALE_BENCH_ASSETS", "10000"))
SCALE_TO = int(os.environ.get("SCALE_BENCH_SCALE_TO", "100000"))
CONCURRENCY = int(os.environ.get("SCALE_BENCH_CONCURRENCY", "16"))
VECTOR_COUNT = int(os.environ.get("SCALE_BENCH_VECTOR_COUNT", "100000"))
VECTOR_DIM = int(os.environ.get("SCALE_BENCH_VECTOR_DIM", "512"))
VECTOR_QUERIES = int(os.environ.get("SCALE_BENCH_VECTOR_QUERIES", "20"))
VECTOR_K = int(os.environ.get("SCALE_BENCH_VECTOR_K", "10"))


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Client:
    def __init__(self, base):
        self.base_url = f"http://127.0.0.1:{base}"

    def request(self, method, path, token=None, body=None, raw=False, timeout=300):
        data = None
        headers = {}
        if token:
            headers["Authorization"] = f"Bearer {token}"
        if body is not None:
            data = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        req = urllib.request.Request(
            self.base_url + path,
            data=data,
            headers=headers,
            method=method,
        )
        started = time.time()
        try:
            with urllib.request.urlopen(req, timeout=timeout) as response:
                payload = response.read()
                status = response.status
        except urllib.error.HTTPError as error:
            payload = error.read()
            status = error.code
        elapsed_ms = (time.time() - started) * 1000.0
        if raw:
            return status, payload, elapsed_ms
        try:
            parsed = json.loads(payload.decode()) if payload else None
        except Exception:
            parsed = payload.decode(errors="replace")
        return status, parsed, elapsed_ms


def process_rss_bytes(pid):
    try:
        status = subprocess.run(
            ["ps", "-o", "rss=", "-p", str(pid)],
            capture_output=True,
            text=True,
            check=False,
        )
        value = status.stdout.strip()
        if value:
            return int(value.split()[0]) * 1024
    except Exception:
        pass
    proc_status = Path(f"/proc/{pid}/status")
    if proc_status.exists():
        for line in proc_status.read_text().splitlines():
            if line.startswith("VmRSS:"):
                return int(line.split()[1]) * 1024
    return 0


def file_size(path):
    return path.stat().st_size if path.exists() else 0


def run_loadtest(port, *args, timeout=900):
    command = [
        str(LOADTEST_BIN),
        "--url",
        f"http://127.0.0.1:{port}/api",
        "--email",
        "scale-bench@immich.local",
        "--password",
        "password",
        *args,
    ]
    result = subprocess.run(command, capture_output=True, text=True, timeout=timeout)
    if result.returncode != 0:
        print(result.stdout, file=sys.stderr)
        print(result.stderr, file=sys.stderr)
        raise RuntimeError(f"loadtest failed with exit code {result.returncode}")
    return json.loads(result.stdout)


def main():
    for binary in [SERVER_BIN, LOADTEST_BIN]:
        if not binary.exists():
            print(f"Missing binary: {binary}", file=sys.stderr)
            return 2
    if not ASSET_FILE.exists():
        print(f"Missing asset: {ASSET_FILE}", file=sys.stderr)
        return 2
    port = free_port()
    work = Path(tempfile.mkdtemp(prefix="immich-scale-bench-"))
    media = work / "media"
    media.mkdir(parents=True)
    database_path = work / "immich.db"
    env = os.environ.copy()
    env.update(
        {
            "IMMICH_HOST": "127.0.0.1",
            "IMMICH_PORT": str(port),
            "IMMICH_DATABASE_PATH": str(database_path),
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
    results = {
        "serverBinary": str(SERVER_BIN),
        "loadtestBinary": str(LOADTEST_BIN),
        "scaleTarget": SCALE_TO,
        "uploadAssetCount": UPLOAD_ASSETS,
        "concurrency": CONCURRENCY,
        "vectorCount": VECTOR_COUNT,
        "vectorDim": VECTOR_DIM,
    }
    try:
        for _ in range(100):
            try:
                status, _, _ = client.request("GET", "/api/server/ping", timeout=2)
                if status == 200:
                    break
            except Exception:
                pass
            time.sleep(0.1)
        else:
            raise RuntimeError("server did not start")
        client.request(
            "POST",
            "/api/auth/admin-sign-up",
            body={"email": "scale-bench@immich.local", "password": "password", "name": "Scale Bench"},
        )
        status, login, _ = client.request(
            "POST",
            "/api/auth/login",
            body={"email": "scale-bench@immich.local", "password": "password"},
        )
        token = login.get("accessToken") if status == 201 and isinstance(login, dict) else None

        print(f"== upload/mixed workload: {UPLOAD_ASSETS} assets, concurrency {CONCURRENCY}")
        baseline_rss = process_rss_bytes(server.pid)
        upload = run_loadtest(
            port,
            "--assets",
            str(UPLOAD_ASSETS),
            "--concurrency",
            str(CONCURRENCY),
            "--mode",
            "mixed",
            "--duration",
            "2",
            "--read-ops",
            "1",
            "--asset-file",
            str(ASSET_FILE),
            "--min-assets",
            str(UPLOAD_ASSETS),
        )
        rss_after_upload = process_rss_bytes(server.pid)
        results["uploadPhase"] = {
            "loadtest": upload,
            "dbBytes": file_size(database_path),
            "walBytes": file_size(Path(str(database_path) + "-wal")),
            "serverRssBytes": rss_after_upload,
            "rssDeltaBytes": max(0, rss_after_upload - baseline_rss),
        }
        print(json.dumps(results["uploadPhase"], indent=2))

        if SCALE_TO > UPLOAD_ASSETS:
            print(f"== scale seed: {SCALE_TO - UPLOAD_ASSETS} additional assets")
            status, seeded, elapsed_ms = client.request(
                "POST",
                "/__test/scale/seed",
                body={"count": SCALE_TO - UPLOAD_ASSETS},
                timeout=600,
            )
            if status != 200:
                raise RuntimeError(f"scale seed failed: {status} {seeded}")
            verify = run_loadtest(
                port,
                "--mode",
                "verify",
                "--min-assets",
                str(SCALE_TO),
                "--asset-file",
                str(ASSET_FILE),
            )
            _, _, stats_ms = client.request("GET", "/api/server/statistics", token=token)
            _, _, timeline_buckets_ms = client.request(
                "GET", "/api/timeline/buckets?size=1000", token=token
            )
            _, _, search_ms = client.request(
                "POST",
                "/api/search/metadata",
                token=token,
                body={"size": 50, "page": 1},
                timeout=300,
            )
            _, _, metrics_ms = client.request("GET", "/metrics")
            results["scalePhase"] = {
                "seeded": seeded,
                "verify": verify,
                "dbBytes": file_size(database_path),
                "walBytes": file_size(Path(str(database_path) + "-wal")),
                "serverRssBytes": process_rss_bytes(server.pid),
                "statisticsMs": stats_ms,
                "timelineBucketsMs": timeline_buckets_ms,
                "searchMetadataMs": search_ms,
                "metricsMs": metrics_ms,
            }
            print(json.dumps(results["scalePhase"], indent=2))

        print(f"== vector benchmark: {VECTOR_COUNT} x {VECTOR_DIM}, queries={VECTOR_QUERIES}, k={VECTOR_K}")
        rss_before_vectors = process_rss_bytes(server.pid)
        status, smart_bench, smart_ms = client.request(
            "POST",
            "/__test/vector-index/bench",
            body={
                "kind": "smart_search",
                "count": VECTOR_COUNT,
                "dim": VECTOR_DIM,
                "queries": VECTOR_QUERIES,
                "k": VECTOR_K,
            },
            timeout=900,
        )
        if status != 200:
            raise RuntimeError(f"smart vector bench failed: {status} {smart_bench}")
        rss_after_smart = process_rss_bytes(server.pid)
        status, face_bench, face_ms = client.request(
            "POST",
            "/__test/vector-index/bench",
            body={
                "kind": "face_search",
                "count": VECTOR_COUNT,
                "dim": VECTOR_DIM,
                "queries": VECTOR_QUERIES,
                "k": VECTOR_K,
            },
            timeout=900,
        )
        if status != 200:
            raise RuntimeError(f"face vector bench failed: {status} {face_bench}")
        rss_after_face = process_rss_bytes(server.pid)
        results["vectorPhase"] = {
            "smartSearch": smart_bench,
            "smartSearchHttpMs": smart_ms,
            "smartSearchRssDeltaBytes": max(0, rss_after_smart - rss_before_vectors),
            "faceClusteringRetrieval": face_bench,
            "faceClusteringHttpMs": face_ms,
            "faceClusteringRssDeltaBytes": max(0, rss_after_face - rss_after_smart),
            "serverRssBytes": rss_after_face,
        }
        print(json.dumps(results["vectorPhase"], indent=2))
        output_path = os.environ.get("SCALE_BENCH_OUTPUT")
        if output_path:
            Path(output_path).write_text(json.dumps(results, indent=2))
        return 0
    finally:
        if server.poll() is None:
            server.send_signal(signal.SIGTERM)
            try:
                server.wait(timeout=10)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=10)
        log.close()
        if os.environ.get("KEEP_SCALE_BENCH_WORK_DIR") != "1":
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
