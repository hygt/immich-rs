#!/usr/bin/env python3
import json
import math
import os
import shutil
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
DEFAULT_BIN = RUST / "target/release/immich-ml"
if not DEFAULT_BIN.exists():
    DEFAULT_BIN = RUST / "target/debug/immich-ml"
ML_BIN = Path(os.environ.get("IMMICH_ML_BIN", DEFAULT_BIN))
MODEL_CACHE = Path(os.environ.get("ML_MODEL_CACHE", Path.home() / ".cache" / "immich_ml"))
MODEL_REVISION = os.environ.get("ML_TEST_REVISION", "main")
MODEL_TTL = int(os.environ.get("ML_TEST_TTL", "5"))
IMAGE_ASSET = ROOT / "e2e/test-assets/metadata/faces/portrait.jpg"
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

    def request(self, method, path, body=None, headers=None, timeout=120, token=None):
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
        if path == "/ping":
            return status, payload.decode(errors="replace")
        try:
            parsed = json.loads(payload.decode()) if payload else None
        except Exception:
            parsed = payload.decode(errors="replace")
        return status, parsed

    def predict(self, entries, image=None, text=None):
        boundary = "----ml-cache-check"
        parts = []
        if entries is not None:
            parts.append(
                (
                    f'--{boundary}\r\nContent-Disposition: form-data; name="entries"\r\n\r\n'
                    f"{json.dumps(entries)}\r\n"
                ).encode()
            )
        if text is not None:
            parts.append(
                (
                    f'--{boundary}\r\nContent-Disposition: form-data; name="text"\r\n\r\n{text}\r\n'
                ).encode()
            )
        if image is not None:
            parts.append(
                (
                    f'--{boundary}\r\nContent-Disposition: form-data; name="image"; filename="image.jpg"\r\n'
                    "Content-Type: image/jpeg\r\n\r\n"
                ).encode()
                + image
                + b"\r\n"
            )
        parts.append(f"--{boundary}--\r\n".encode())
        return self.request(
            "POST",
            "/predict",
            body=b"".join(parts),
            headers={"Content-Type": f"multipart/form-data; boundary={boundary}"},
            timeout=300,
        )


def start_ml(cache_folder, port, ttl=None, offline=True, revision="main"):
    ttl = MODEL_TTL if ttl is None else ttl
    env = os.environ.copy()
    env.update(
        {
            "IMMICH_HOST": "127.0.0.1",
            "IMMICH_PORT": str(port),
            "MACHINE_LEARNING_CACHE_FOLDER": str(cache_folder),
            "MACHINE_LEARNING_MODEL_REVISION": revision,
            "MACHINE_LEARNING_MODEL_TTL": str(ttl),
            "MACHINE_LEARNING_OPENVINO_DEVICE": "CPU",
            "MACHINE_LEARNING_OFFLINE": "true" if offline else "false",
            "HF_HUB_OFFLINE": "true" if offline else "false",
            "NO_COLOR": "1",
        }
    )
    for key in [
        "MACHINE_LEARNING_PRELOAD__CLIP__VISUAL",
        "MACHINE_LEARNING_PRELOAD__CLIP__TEXTUAL",
        "MACHINE_LEARNING_PRELOAD__FACIAL_RECOGNITION__DETECTION",
        "MACHINE_LEARNING_PRELOAD__FACIAL_RECOGNITION__RECOGNITION",
    ]:
        env.pop(key, None)
    log_path = Path(cache_folder) / "ml.log"
    log = open(log_path, "w")
    process = subprocess.Popen([str(ML_BIN)], env=env, stdout=log, stderr=subprocess.STDOUT)
    client = Client(port)
    deadline = time.time() + 20
    while time.time() < deadline:
        try:
            status, _ = client.request("GET", "/ping", timeout=2)
            if status == 200:
                break
        except Exception:
            pass
        time.sleep(0.1)
    else:
        process.terminate()
        log.close()
        raise RuntimeError(f"immich-ml did not start: {log_path.read_text()}")
    return process, client, log


def stop_ml(process, log):
    process.terminate()
    try:
        process.wait(timeout=5)
    except Exception:
        process.kill()
        process.wait(timeout=5)
    log.close()


def embedding_vector(encoded):
    return [float(value) for value in encoded.strip("[]").split(",") if value]


def cosine(left, right):
    dot = sum(a * b for a, b in zip(left, right))
    ln = math.sqrt(sum(a * a for a in left))
    rn = math.sqrt(sum(b * b for b in right))
    return dot / (ln * rn) if ln and rn else 0.0


def model_present(cache, model, revision, task):
    base = cache / task / model
    if revision != "main":
        base = base / revision
    if task == "clip":
        return (base / "visual" / "model.onnx").is_file() or (base / "textual" / "model.onnx").is_file()
    return (base / "detection" / "model.onnx").is_file() and (base / "recognition" / "model.onnx").is_file()


def check_golden():
    fixture_path = RUST / "fixtures" / "ml-golden.json"
    if not fixture_path.exists():
        return
    fixture = json.loads(fixture_path.read_text())
    by_revision = {}
    for entry in fixture.get("entries", []):
        by_revision.setdefault(entry.get("revision", "main"), []).append(entry)
    for revision, entries in by_revision.items():
        present = [
            entry
            for entry in entries
            if model_present(
                MODEL_CACHE,
                entry["model"],
                revision,
                "facial-recognition" if entry["model"] == "buffalo_l" else "clip",
            )
        ]
        if not present:
            print(f"== skipped ML golden fixtures for revision {revision} (models not cached)")
            continue
        print(f"== ML golden fixtures (revision {revision})")
        process, client, log = start_ml(
            MODEL_CACHE,
            free_port(),
            ttl=0,
            offline=True,
            revision=revision,
        )
        try:
            for entry in present:
                image = None
                text = None
                if "image" in entry["input"]:
                    image = (ROOT / "e2e/test-assets" / entry["input"]["image"]).read_bytes()
                if "text" in entry["input"]:
                    text = entry["input"]["text"]
                if entry["model"] == "buffalo_l":
                    status, body = client.predict(
                        {
                            "facial-recognition": {
                                "detection": {"modelName": entry["model"], "options": {"minScore": 0.5}},
                                "recognition": {"modelName": entry["model"]},
                            }
                        },
                        image=image,
                    )
                    faces = body.get("facial-recognition") if isinstance(body, dict) else None
                    actual = faces[0]["embedding"] if status == 200 and faces else None
                elif text is not None:
                    options = {}
                    if "language" in entry["input"]:
                        options["language"] = entry["input"]["language"]
                    status, body = client.predict(
                        {"clip": {"textual": {"modelName": entry["model"], "options": options}}},
                        text=text,
                    )
                    actual = body.get("clip") if status == 200 and isinstance(body, dict) else None
                else:
                    status, body = client.predict(
                        {"clip": {"visual": {"modelName": entry["model"]}}},
                        image=image,
                    )
                    actual = body.get("clip") if status == 200 and isinstance(body, dict) else None
                if actual is None:
                    check(False, f"golden {entry['name']} prediction failed: {status} {body}")
                    continue
                actual_vector = embedding_vector(actual)
                expected_vector = entry["embedding"]
                similarity = cosine(actual_vector, expected_vector)
                check(
                    len(actual_vector) == entry["dimension"] and similarity >= 0.99,
                    f"golden {entry['name']} matches fixture (cosine={similarity:.4f})",
                )
        finally:
            stop_ml(process, log)


def check_model_switch_invalidation():
    server_bin = Path(
        os.environ.get(
            "IMMICH_SERVER_BIN",
            RUST / "target/release" / "immich-server"
            if (RUST / "target/release" / "immich-server").exists()
            else RUST / "target/debug" / "immich-server",
        )
    )
    if not server_bin.exists():
        print("== skipped model-switch invalidation check (server binary not built)")
        return
    print("== model-switch invalidation of migrated/re-embeddable smart-search rows")
    work = Path(tempfile.mkdtemp(prefix="immich-ml-switch-check-"))
    media = work / "media"
    media.mkdir()
    port = free_port()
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
    process = subprocess.Popen([str(server_bin)], env=env, stdout=log, stderr=subprocess.STDOUT)
    client = Client(port)
    try:
        deadline = time.time() + 20
        while time.time() < deadline:
            try:
                status, _ = client.request("GET", "/api/server/ping", timeout=2)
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
            body={"email": "ml-switch@immich.local", "password": "password", "name": "ML Switch"},
        )
        status, login = client.request(
            "POST",
            "/api/auth/login",
            body={"email": "ml-switch@immich.local", "password": "password"},
        )
        token = login.get("accessToken") if isinstance(login, dict) else None
        if not check(bool(token), "server admin login for config switch check"):
            return

        def seed_and_entries():
            status, _ = client.request(
                "POST",
                "/__test/vector-index/seed",
                body={"count": 5, "dim": 32, "k": 5},
            )
            status2, parity = client.request(
                "GET",
                "/__test/vector-index/parity?kind=smart_search&queries=1&k=5",
            )
            return status, status2, parity

        status, parity_status, parity = seed_and_entries()
        check(
            status == 201 and parity_status == 200 and parity.get("entries") == 5,
            "seed smart_search vectors before config switch",
        )
        status, _ = client.request(
            "PUT",
            "/api/system-config",
            token=token,
            body={"machineLearning": {"clip": {"modelName": "ViT-B-32__openai"}}},
        )
        check(status == 200, "switch clip model in system config")
        status, parity = client.request(
            "GET",
            "/__test/vector-index/parity?kind=smart_search&queries=1&k=5",
        )
        check(
            status == 200 and parity.get("entries") == 0,
            "CLIP model change clears smart_search embeddings for re-embedding",
        )
        status, parity_status, parity = seed_and_entries()
        status, _ = client.request(
            "PUT",
            "/api/system-config",
            token=token,
            body={"newVersionCheck": {"enabled": False, "channel": "stable"}},
        )
        status2, parity2 = client.request(
            "GET",
            "/__test/vector-index/parity?kind=smart_search&queries=1&k=5",
        )
        check(
            status == 200 and status2 == 200 and parity2.get("entries") == 5,
            "unrelated config change keeps smart_search embeddings",
        )
    finally:
        process.terminate()
        try:
            process.wait(timeout=5)
        except Exception:
            process.kill()
        log.close()
        shutil.rmtree(work, ignore_errors=True)


def main():
    if not ML_BIN.exists():
        print(f"immich-ml binary not found: {ML_BIN}", file=sys.stderr)
        return 2
    print("== offline mode, model names, and missing cache")
    work = Path(tempfile.mkdtemp(prefix="immich-ml-cache-check-"))
    empty_cache = work / "empty-cache"
    empty_cache.mkdir()
    process, client, log = start_ml(empty_cache, free_port(), ttl=MODEL_TTL, offline=True)
    try:
        status, models = client.request("GET", "/models")
        check(
            status == 200
            and models.get("offline") is True
            and models.get("ttlSeconds") == MODEL_TTL
            and models.get("visual") == [],
            "ML cache status reports offline mode, TTL, and empty cache",
        )
        status, body = client.predict(
            {"clip": {"textual": {"modelName": "ViT-B-16-SigLIP2__webli"}}},
            text="a photo of a red bicycle",
        )
        check(
            status >= 400 and "Offline mode" in str(body),
            "default SigLIP2 model name is accepted and fails offline without network",
        )
        status, body = client.predict(
            {
                "clip": {
                    "textual": {
                        "modelName": "XLM-Roberta-Large-Vit-B-32",
                        "options": {"language": "fr"},
                    }
                }
            },
            text="une photo de vélo",
        )
        check(
            status >= 400 and "Offline mode" in str(body),
            "MCLIP multilingual model name/language option is accepted offline",
        )
        status, body = client.predict(
            {"clip": {"textual": {"modelName": "not-a-model"}}},
            text="test",
        )
        check(
            status == 422 and "Invalid request format" in str(body),
            "unknown model names are rejected as invalid requests",
        )
        status, body = client.predict(
            {"clip": {"textual": {"modelName": "ViT-B-32__openai"}}},
            text="test",
        )
        check(
            status >= 400 and "Offline mode" in str(body),
            "offline mode does not attempt model download when cache is missing",
        )
    finally:
        stop_ml(process, log)

    expected_clip = MODEL_CACHE / "clip" / "ViT-B-32__openai" / "visual" / "model.onnx"
    if MODEL_REVISION != "main":
        expected_clip = MODEL_CACHE / "clip" / "ViT-B-32__openai" / MODEL_REVISION / "visual" / "model.onnx"
    if not expected_clip.exists():
        print(f"== skipped cached model/TTL checks (no model at {expected_clip}; set ML_MODEL_CACHE)")
    else:
        print(f"== custom cache path, predictions, and TTL eviction ({MODEL_CACHE})")
        process, client, log = start_ml(
            MODEL_CACHE,
            free_port(),
            ttl=MODEL_TTL,
            offline=True,
            revision=MODEL_REVISION,
        )
        try:
            entries = {"clip": {"textual": {"modelName": "ViT-B-32__openai"}}}
            status, first = client.predict(entries, text="a mountain lake at sunset")
            check(status == 200 and isinstance(first.get("clip"), str), "text prediction loads cached model offline")
            status, second = client.predict(entries, text="a mountain lake at sunset")
            check(
                status == 200
                and cosine(embedding_vector(first["clip"]), embedding_vector(second["clip"])) > 0.9999,
                "text embeddings are deterministic",
            )
            status, models = client.request("GET", "/models")
            check(
                status == 200 and "ViT-B-32__openai" in models.get("textual", []),
                "loaded textual model is reported in cache stats",
            )
            image_bytes = IMAGE_ASSET.read_bytes()
            status, visual = client.predict(
                {"clip": {"visual": {"modelName": "ViT-B-32__openai"}}},
                image=image_bytes,
            )
            check(
                status == 200 and isinstance(visual.get("clip"), str) and len(embedding_vector(visual["clip"])) == 512,
                "visual prediction loads cached model offline",
            )
            status, face = client.predict(
                {
                    "facial-recognition": {
                        "detection": {"modelName": "buffalo_l", "options": {"minScore": 0.5}},
                        "recognition": {"modelName": "buffalo_l"},
                    }
                },
                image=image_bytes,
            )
            faces = face.get("facial-recognition") if isinstance(face, dict) else None
            check(
                status == 200
                and isinstance(faces, list)
                and len(faces) > 0
                and len(embedding_vector(faces[0]["embedding"])) == 512,
                "face detection/recognition loads cached models offline",
            )
            status, models = client.request("GET", "/models")
            check(
                status == 200
                and "ViT-B-32__openai" in models.get("visual", [])
                and "buffalo_l" in models.get("detection", [])
                and "buffalo_l" in models.get("recognition", []),
                "all loaded models reported before TTL",
            )
            deadline = time.time() + max(15, MODEL_TTL * 3)
            cleared = False
            while time.time() < deadline:
                _, models = client.request("GET", "/models")
                if not any(models.get(kind) for kind in ["visual", "textual", "detection", "recognition"]):
                    cleared = True
                    break
                time.sleep(0.5)
            check(cleared, "idle models are evicted after configured TTL")
        finally:
            stop_ml(process, log)
    check_golden()
    check_model_switch_invalidation()
    shutil.rmtree(work, ignore_errors=True)
    print("ML cache check passed" if not FAILURES else f"ML cache check failed ({len(FAILURES)} failures)")
    return 0 if not FAILURES else 1


if __name__ == "__main__":
    sys.exit(main())
