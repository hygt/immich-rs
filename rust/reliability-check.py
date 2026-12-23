#!/usr/bin/env python3
import json
import os
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RUST = ROOT / "rust"
SERVER_BIN = Path(os.environ.get("IMMICH_SERVER_BIN", RUST / "target/debug/immich-server"))
ADMIN_BIN = Path(os.environ.get("IMMICH_ADMIN_BIN", RUST / "target/debug/immich-admin"))
MIGRATE_BIN = Path(os.environ.get("IMMICH_MIGRATE_BIN", RUST / "target/debug/immich-migrate-pg"))
LOADTEST_BIN = Path(os.environ.get("IMMICH_LOADTEST_BIN", RUST / "target/debug/immich-loadtest"))
ASSET_FILE = Path(os.environ.get("REL_LOADTEST_ASSET", ROOT / "e2e/test-assets/albums/nature/silver_fir.jpg"))
PG_URL = os.environ.get("PG_URL", "")
SCALE_ASSETS = int(os.environ.get("RELIABILITY_SCALE_ASSETS", "10000"))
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


def run(command, env=None, timeout=180, input_text=None):
    return subprocess.run(
        [str(item) for item in command],
        env=env,
        input=input_text,
        text=True,
        capture_output=True,
        timeout=timeout,
    )


def wait_for(condition, timeout, interval=0.2):
    deadline = time.time() + timeout
    while time.time() < deadline:
        value = condition()
        if value:
            return value
        time.sleep(interval)
    return None


class Client:
    def __init__(self, base):
        self.base = f"http://127.0.0.1:{base}"

    def request(self, method, path, token=None, body=None, raw=False, timeout=30):
        data = None
        headers = {}
        if token:
            headers["Authorization"] = f"Bearer {token}"
        if body is not None:
            data = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        req = urllib.request.Request(
            self.base + path,
            data=data,
            headers=headers,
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


class Server:
    def __init__(self, work, database_path, media_path, port):
        self.work = work
        self.database_path = database_path
        self.media_path = media_path
        self.port = port
        self.process = None
        self.log = work / "server.log"

    def env(self):
        env = os.environ.copy()
        env.update(
            {
                "IMMICH_HOST": "127.0.0.1",
                "IMMICH_PORT": str(self.port),
                "IMMICH_DATABASE_PATH": str(self.database_path),
                "IMMICH_MEDIA_LOCATION": str(self.media_path),
                "IMMICH_ENV": "testing",
                "IMMICH_CONFIG_MACHINE_LEARNING_ENABLED": "false",
                "IMMICH_GEODATA_DIR": str(RUST / "geodata"),
            }
        )
        return env

    def start(self):
        output = open(self.log, "a")
        self.process = subprocess.Popen(
            [str(SERVER_BIN)],
            env=self.env(),
            stdout=output,
            stderr=subprocess.STDOUT,
        )
        client = Client(self.port)
        if not wait_for(lambda: self._ping(client), 40, 0.2):
            output.close()
            raise RuntimeError("server did not become ready")
        output.close()

    @staticmethod
    def _ping(client):
        try:
            status, _ = client.request("GET", "/api/server/ping", timeout=2)
            return status == 200
        except Exception:
            return False

    def stop(self, sig=signal.SIGTERM):
        if self.process is not None and self.process.poll() is None:
            self.process.send_signal(sig)
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=10)
        self.process = None

    def kill(self):
        if self.process is not None and self.process.poll() is None:
            self.process.send_signal(signal.SIGKILL)
            self.process.wait(timeout=10)
        self.process = None


def queue_counts(client, token):
    status, body = client.request("GET", "/api/jobs", token=token)
    if status != 200 or not isinstance(body, dict):
        return None
    active = 0
    waiting = 0
    failed = 0
    for queue in body.values():
        counts = queue.get("jobCounts", {})
        active += counts.get("active", 0)
        waiting += counts.get("waiting", 0)
        failed += counts.get("failed", 0)
    return active, waiting, failed


def wait_queues(client, token, timeout=60):
    def check_idle():
        counts = queue_counts(client, token)
        if counts is None:
            return None
        active, waiting, failed = counts
        return counts if active == 0 and waiting == 0 else None

    return wait_for(check_idle, timeout, 0.3)


def admin_env(server):
    env = server.env()
    return env


def run_admin(admin_command, server, timeout=60):
    return run([ADMIN_BIN, admin_command], env=admin_env(server), timeout=timeout)


def loadtest(server, *args, timeout=180):
    command = [
        LOADTEST_BIN,
        "--url",
        f"http://127.0.0.1:{server.port}/api",
        "--email",
        "reliability@immich.local",
        "--password",
        "password",
        *args,
    ]
    return run(command, timeout=timeout)


def spawn_loadtest(server, *args):
    command = [
        str(LOADTEST_BIN),
        "--url",
        f"http://127.0.0.1:{server.port}/api",
        "--email",
        "reliability@immich.local",
        "--password",
        "password",
        *args,
    ]
    return subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)


def validate_sqlite(path, minimum_assets):
    connection = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    try:
        integrity = connection.execute("PRAGMA integrity_check").fetchone()[0]
        foreign_keys = connection.execute("PRAGMA foreign_key_check").fetchall()
        assets = connection.execute("SELECT COUNT(*) FROM asset").fetchone()[0]
        users = connection.execute("SELECT COUNT(*) FROM user").fetchone()[0]
    finally:
        connection.close()
    return integrity, foreign_keys, assets, users


def psql(pg_url, arguments, input_text=None):
    command = ["psql", pg_url, "-v", "ON_ERROR_STOP=1", "-q", *arguments]
    return run(command, input_text=input_text, timeout=120)


def migration_command(values):
    return [
        MIGRATE_BIN,
        "--pg-url",
        values["pg_url"],
        "--sqlite",
        values["sqlite"],
        "--tables",
        values["tables"],
        "--media-root",
        values["media_root"],
    ]


def run_migration_reliability(work):
    if not PG_URL:
        print("== postgres migration reliability checks skipped (set PG_URL to a disposable Postgres database)")
        return
    if not shutil.which("psql"):
        print("== postgres migration reliability checks skipped (psql not found)")
        return
    print("== postgres fixture, multi-process access, and crash migration checks")
    fixture = psql(PG_URL, ["-f", str(RUST / "fixtures/migration-minimal.sql")])
    if not check(fixture.returncode == 0, "load minimal Postgres fixture"):
        print(fixture.stderr[-1000:])
        return
    scale_sql = f"""
INSERT INTO asset (id, "ownerId", type, "originalPath", "fileCreatedAt", "fileModifiedAt", "isFavorite", checksum, "updatedAt", "createdAt", "originalFileName", "localDateTime", status, "updateId")
SELECT
  ('40000000-0000-4000-8000-' || lpad((1000 + seq)::text, 12, '0'))::uuid,
  '30000000-0000-4000-8000-000000000001'::uuid,
  'IMAGE',
  '/data/upload/asset1.jpg',
  '2024-01-01T12:00:00Z'::timestamptz,
  '2024-01-01T12:00:00Z'::timestamptz,
  false,
  decode('000102030405060708090a0b0c0d0e0f10111213', 'hex'),
  '2024-01-01T12:00:00Z'::timestamptz,
  '2024-01-01T12:00:00Z'::timestamptz,
  'scale_' || seq || '.jpg',
  '2024-01-01T12:00:00Z'::timestamptz,
  'active',
  ('50000000-0000-4000-8000-' || lpad((1000 + seq)::text, 12, '0'))::uuid
FROM generate_series(1, {SCALE_ASSETS}) AS seq;
INSERT INTO asset_exif ("assetId", make, model, "exifImageWidth", "exifImageHeight", "fileSizeInByte", "timeZone", rating, "updatedAt", "updateId")
SELECT
  ('40000000-0000-4000-8000-' || lpad((1000 + seq)::text, 12, '0'))::uuid,
  'TestCam',
  'Model X',
  100,
  80,
  1234,
  'UTC',
  0,
  '2024-01-01T12:00:00Z'::timestamptz,
  ('60000000-0000-4000-8000-' || lpad((1000 + seq)::text, 12, '0'))::uuid
FROM generate_series(1, {SCALE_ASSETS}) AS seq;
"""
    seeded = psql(PG_URL, [], input_text=scale_sql)
    if not check(seeded.returncode == 0, f"seed {SCALE_ASSETS} scale assets in Postgres"):
        print(seeded.stderr[-1000:])
        return
    tables = "cluster_group,user,asset,asset_exif,asset_metadata,asset_keyframe,smart_search,system_metadata"
    media = work / "migrate-media"
    (media / "upload").mkdir(parents=True, exist_ok=True)
    shutil.copyfile(ASSET_FILE, media / "upload" / "asset1.jpg")
    migrated_db = work / "migrated.db"
    report_path = work / "migrate-report.json"
    values = {
        "pg_url": PG_URL,
        "sqlite": str(migrated_db),
        "tables": tables,
        "media_root": str(media),
    }
    result = run([*migration_command(values), "--report-json", str(report_path)], timeout=300)
    ok = check(result.returncode == 0, "scale migration with fixture and media root")
    if ok:
        report = json.loads(report_path.read_text())
        verification = report.get("verification", {})
        check(report.get("mode") == "migrate", "migration report mode is migrate")
        check(
            verification.get("assetChecksums", {}).get("total") == SCALE_ASSETS + 1,
            f"migrated {SCALE_ASSETS + 1} asset rows",
        )
        check(
            verification.get("media", {}).get("checked") == SCALE_ASSETS + 1
            and verification.get("media", {}).get("missing") == 0,
            "all migrated media paths verified under --media-root",
        )
        check(not report.get("foreignKeyViolations"), "scale migration foreign keys ok")
    else:
        print(result.stderr[-1000:])
        print(result.stdout[-1000:])

    migration_server = Server(work / "migrated-server", migrated_db, media, free_port())
    (work / "migrated-server").mkdir(parents=True, exist_ok=True)
    migration_server.start()
    try:
        client = Client(migration_server.port)
        status, body = client.request("GET", "/readyz")
        check(status == 200 and body.get("database") is True, "server opens migrated database")
        verify_running = run([*migration_command(values), "--verify-only"], timeout=120)
        check(verify_running.returncode == 0, "migrate --verify-only succeeds while server holds DB")
        admin_running = run_admin("list-users", migration_server)
        check(
            admin_running.returncode == 0 and "admin@example.com" in admin_running.stdout,
            "immich-admin list-users works while server is running",
        )
    finally:
        migration_server.stop()

    crash_db = work / "crash-migrate.db"
    crash_values = {**values, "sqlite": str(crash_db)}
    crash_log = work / "crash-migrate.log"
    with open(crash_log, "w") as output:
        process = subprocess.Popen(
            [str(item) for item in migration_command(crash_values)],
            stdout=output,
            stderr=subprocess.STDOUT,
        )
        time.sleep(0.35)
        killed = process.poll() is None
        if killed:
            process.send_signal(signal.SIGKILL)
        process.wait(timeout=30)
    check(killed, "interrupted an in-flight migration with SIGKILL")
    crash_env = os.environ.copy()
    crash_env.update(
        {
            "IMMICH_DATABASE_PATH": str(crash_db),
            "IMMICH_MEDIA_LOCATION": str(media),
            "IMMICH_ENV": "testing",
            "IMMICH_CONFIG_MACHINE_LEARNING_ENABLED": "false",
        }
    )
    offline = run([ADMIN_BIN, "schema-check"], env=crash_env, timeout=120)
    check(
        offline.returncode == 0 and "Database integrity: ok" in offline.stdout,
        "offline schema-check passes after SIGKILL during migration",
    )
    resumed = run([*migration_command(crash_values), "--resume"], timeout=300)
    check(resumed.returncode == 0, "migration --resume completes after SIGKILL")
    if resumed.returncode == 0:
        verified = run([*migration_command(crash_values), "--verify-only"], timeout=120)
        check(verified.returncode == 0, "verify-only passes after resumed migration")
        integrity, foreign_keys, assets, users = validate_sqlite(crash_db, 1)
        check(
            integrity == "ok" and not foreign_keys and assets == SCALE_ASSETS + 1 and users >= 1,
            "resumed migration database integrity and row counts",
        )


def main():
    for binary in [SERVER_BIN, ADMIN_BIN, MIGRATE_BIN, LOADTEST_BIN]:
        if not binary.exists():
            print(f"Missing binary: {binary}", file=sys.stderr)
            return 2
    if not ASSET_FILE.exists():
        print(f"Missing loadtest asset: {ASSET_FILE}", file=sys.stderr)
        return 2
    work = Path(os.environ.get("RELIABILITY_WORK_DIR", tempfile.mkdtemp(prefix="immich-reliability-")))
    if not work.exists():
        work.mkdir(parents=True)
    media = work / "media"
    media.mkdir(parents=True, exist_ok=True)
    database_path = work / "immich.db"
    port = free_port()
    server = Server(work, database_path, media, port)
    print(f"== reliability workdir: {work}")
    try:
        print("== startup, bootstrap, and mixed workload")
        server.start()
        client = Client(port)
        status, _ = client.request(
            "POST",
            "/api/auth/admin-sign-up",
            body={"email": "reliability@immich.local", "password": "password", "name": "Reliability"},
        )
        check(status in (200, 201), "admin signup")
        status, login = client.request(
            "POST",
            "/api/auth/login",
            body={"email": "reliability@immich.local", "password": "password"},
        )
        token = login.get("accessToken") if isinstance(login, dict) else None
        check(status == 201 and bool(token), "admin login")
        mixed = loadtest(
            server,
            "--assets",
            "40",
            "--concurrency",
            "8",
            "--mode",
            "mixed",
            "--duration",
            "1",
            "--read-ops",
            "1",
            "--asset-file",
            str(ASSET_FILE),
            "--min-assets",
            "40",
        )
        check(mixed.returncode == 0, "mixed workload upload/read/write completed")
        if mixed.returncode != 0:
            print(mixed.stdout[-1500:])
            print(mixed.stderr[-1500:])

        print("== concurrent server/admin access and schema checks")
        load_process = spawn_loadtest(
            server,
            "--assets",
            "20",
            "--concurrency",
            "4",
            "--mode",
            "mixed",
            "--duration",
            "2",
            "--read-ops",
            "2",
            "--asset-file",
            str(ASSET_FILE),
            "--min-assets",
            "0",
        )
        schema_online = run_admin("schema-check", server)
        users_online = run_admin("list-users", server)
        load_output, _ = load_process.communicate(timeout=120)
        check(schema_online.returncode == 0, "immich-admin schema-check succeeds while server is under load")
        check(
            users_online.returncode == 0 and "reliability@immich.local" in users_online.stdout,
            "immich-admin list-users succeeds while server is under load",
        )
        check(load_process.returncode == 0, "concurrent mixed workload completed without errors")
        if load_process.returncode != 0:
            print(load_output[-1500:])

        print("== backup snapshot, WAL checkpoint, and active-job handling")
        load_process = spawn_loadtest(
            server,
            "--assets",
            "30",
            "--concurrency",
            "4",
            "--mode",
            "mixed",
            "--duration",
            "2",
            "--read-ops",
            "1",
            "--asset-file",
            str(ASSET_FILE),
            "--min-assets",
            "0",
        )
        status, _ = client.request("POST", "/api/jobs", token=token, body={"name": "backup-database"})
        check(status == 204, "enqueue backup database job")
        backups = wait_for(
            lambda: (
                client.request("GET", "/api/admin/database-backups", token=token)[1].get("backups", [])
                if client.request("GET", "/api/admin/database-backups", token=token)[0] == 200
                else []
            ),
            30,
            0.2,
        )
        load_output, _ = load_process.communicate(timeout=120)
        check(load_process.returncode == 0, "workload during backup completed without errors")
        check(bool(backups), "backup job produced a backup file")
        jobs = wait_queues(client, token, 60)
        check(jobs is not None, "queues drained after backup under load")
        if backups:
            backup_path = media / "backups" / backups[0]["filename"]
            integrity, foreign_keys, assets, users = validate_sqlite(backup_path, 40)
            check(integrity == "ok" and not foreign_keys, "backup snapshot integrity ok")
            check(assets >= 40 and users >= 1, "backup snapshot contains assets and users")
        status, metrics_raw = client.request("GET", "/metrics", raw=True)
        metrics_text = metrics_raw.decode()
        check(status == 200 and "immich_jobs{" in metrics_text, "metrics available after backup job")
        wal_path = Path(str(database_path) + "-wal")
        print(f"       db_bytes={database_path.stat().st_size} wal_bytes={wal_path.stat().st_size if wal_path.exists() else 0}")

        print("== crash during upload/jobs and restart recovery")
        crash_load = spawn_loadtest(
            server,
            "--assets",
            "200",
            "--concurrency",
            "8",
            "--mode",
            "upload",
            "--asset-file",
            str(ASSET_FILE),
            "--min-assets",
            "0",
        )
        time.sleep(0.5)
        server.kill()
        try:
            crash_load.wait(timeout=10)
        except subprocess.TimeoutExpired:
            crash_load.kill()
            crash_load.wait(timeout=10)
        offline = run_admin("schema-check", server)
        check(
            offline.returncode == 0 and "Database integrity: ok" in offline.stdout,
            "offline schema-check passes after SIGKILL during upload/jobs",
        )
        server.start()
        status, login = client.request(
            "POST",
            "/api/auth/login",
            body={"email": "reliability@immich.local", "password": "password"},
        )
        token = login.get("accessToken") if isinstance(login, dict) else token
        jobs = wait_queues(client, token, 90)
        check(jobs is not None, "queued jobs recover and drain after SIGKILL restart")
        verify = loadtest(server, "--mode", "verify", "--min-assets", "40", "--asset-file", str(ASSET_FILE))
        check(verify.returncode == 0, "assets remain queryable after crash recovery")
        post_upload = loadtest(
            server,
            "--assets",
            "5",
            "--concurrency",
            "2",
            "--mode",
            "upload",
            "--asset-file",
            str(ASSET_FILE),
            "--min-assets",
            "45",
        )
        check(post_upload.returncode == 0, "writes succeed after crash recovery")
        online = run_admin("schema-check", server)
        check(
            online.returncode == 0 and "Database integrity: ok" in online.stdout,
            "online schema-check passes after crash recovery",
        )
        server.stop()
        wal_path = Path(str(database_path) + "-wal")
        wal_before = wal_path.stat().st_size if wal_path.exists() else 0
        checkpoint = run_admin("checkpoint", server)
        wal_after = wal_path.stat().st_size if wal_path.exists() else 0
        check(
            checkpoint.returncode == 0 and "WAL checkpoint complete" in checkpoint.stdout,
            "offline immich-admin checkpoint succeeds",
        )
        check(wal_after <= wal_before, f"WAL checkpoint compacts WAL ({wal_before} -> {wal_after} bytes)")
        final = run_admin("schema-check", server)
        check(
            final.returncode == 0 and "Database integrity: ok" in final.stdout,
            "final offline schema-check passes",
        )
        run_migration_reliability(work)
        print("reliability check passed" if not FAILURES else f"reliability check failed ({len(FAILURES)} failures)")
        return 0 if not FAILURES else 1
    finally:
        server.stop()
        if os.environ.get("KEEP_RELIABILITY_WORK_DIR") != "1":
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
