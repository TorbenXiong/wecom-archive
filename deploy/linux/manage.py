#!/usr/bin/env python3
"""Linux service supervisor. Only the operator can select an offline release directory."""
import concurrent.futures
import contextlib
import fcntl
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.parse
import urllib.request
import uuid

REPO = "TorbenXiong/wecom-archive"
LATEST = f"https://api.github.com/repos/{REPO}/releases/latest"
BUNDLE = "WeComArchive-linux-x86_64.tar.gz"
TEMPLATE = "WeComArchive.exe"
PROGRAM = "wecom-archive-server"
BASE = Path(__file__).resolve().parent
LIMIT = 256 * 1024 * 1024


def ensure(condition):
    if not condition:
        raise ValueError("invalid release or state")


def version(value):
    ensure(re.fullmatch(r"(0|[1-9][0-9]{0,8})(\.(0|[1-9][0-9]{0,8})){2}", value))
    return tuple(map(int, value.split(".")))


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(262144), b""):
            result.update(chunk)
    return result.hexdigest()


class ReleaseRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        url = urllib.parse.urlsplit(newurl)
        ensure(url.scheme == "https" and url.netloc in {
            "github.com", "release-assets.githubusercontent.com", "objects.githubusercontent.com",
        })
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def source(url, name):
    directory = os.getenv("WECOM_ARCHIVE_RELEASE_DIR")
    if directory:
        path = Path(directory) / name
        ensure(path.is_absolute() and not path.is_symlink() and path.is_file())
        return path.open("rb")
    request = urllib.request.Request(url, headers={"User-Agent": "WeComArchive-Update"})
    return urllib.request.build_opener(ReleaseRedirect()).open(request, timeout=25)


def check(current, template):
    with source(LATEST, "release.json") as stream:
        body = stream.read(1048577)
        ensure(len(body) <= 1048576)
    release = json.loads(body)
    ensure(release["draft"] is False and release["prerelease"] is False)
    tag = release["tag_name"]
    latest = tag.removeprefix("v")
    if version(latest) <= version(current):
        return None
    assets = {}
    for name in ([BUNDLE, TEMPLATE] if template else [BUNDLE]):
        asset, = [a for a in release["assets"] if a["name"] == name]
        url = f"https://github.com/{REPO}/releases/download/{tag}/{name}"
        ensure(asset["browser_download_url"] == url and 0 < asset["size"] <= LIMIT)
        ensure(re.fullmatch("sha256:[0-9a-f]{64}", asset["digest"]))
        assets[name] = (url, asset["size"], asset["digest"][7:])
    return latest, assets


def download(folder, name, asset):
    url, size, expected = asset
    path = folder / name
    deadline = time.monotonic() + 600
    with source(url, name) as stream, path.open("xb") as out:
        while chunk := stream.read(262144):
            ensure(out.tell() + len(chunk) <= size and time.monotonic() < deadline)
            out.write(chunk)
        ensure(out.tell() == size)
        out.flush()
        os.fsync(out.fileno())
    ensure(digest(path) == expected)


def binary_version(executable):
    return subprocess.check_output([executable, "--version"], text=True, timeout=15).strip()


def stage(home, offer):
    latest, assets = offer
    with tempfile.TemporaryDirectory(dir=home, prefix="download-") as tmp:
        folder = Path(tmp)
        for name, asset in assets.items():
            download(folder, name, asset)
        # Never unpack Docker layers, links, paths, or scripts supplied by an archive.
        binary = folder / PROGRAM
        with tarfile.open(folder / BUNDLE, "r|gz") as archive:
            for index, item in enumerate(archive):
                ensure(index < 64 and item.offset_data + item.size <= LIMIT * 2)
                if item.name != BUNDLE[:-7] + "/" + PROGRAM:
                    continue
                ensure(item.isreg() and not item.issparse() and 0 < item.size <= 100 * 1024 * 1024)
                with archive.extractfile(item) as src, binary.open("xb") as out:
                    shutil.copyfileobj(src, out)
                    ensure(out.tell() == item.size)
                    out.flush()
                    os.fsync(out.fileno())
        (folder / BUNDLE).unlink()
        binary.chmod(0o500)
        ensure(binary_version(binary) == latest)
        chosen = {"id": uuid.uuid4().hex, "version": latest, "sha256": digest(binary)}
        if TEMPLATE in assets:
            chosen["template"] = assets[TEMPLATE][2]
        folder.rename(home / chosen["id"])
        return chosen


def sync_dir(path):
    fd = os.open(path, os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def write_json(path, data):
    tmp = path.with_name(uuid.uuid4().hex + ".partial")
    with tmp.open("x") as out:
        json.dump(data, out)
        out.flush()
        os.fsync(out.fileno())
    tmp.replace(path)
    sync_dir(path.parent)


def program(home, active):
    env = os.environ.copy()
    if not active:
        return BASE / PROGRAM, env
    ensure(re.fullmatch("[a-f0-9]{32}", active["id"]))
    folder = home / active["id"]
    binary = folder / PROGRAM
    ensure(not folder.is_symlink() and not binary.is_symlink() and digest(binary) == active["sha256"])
    if env.get("WECOM_ARCHIVE_COLLECTOR_TEMPLATE") and "template" in active:
        env.update(WECOM_ARCHIVE_COLLECTOR_TEMPLATE=str(folder / TEMPLATE),
                   WECOM_ARCHIVE_COLLECTOR_SHA256=active["template"],
                   WECOM_ARCHIVE_COLLECTOR_VERSION=active["version"])
    return binary, env


def maintenance(home, active, *args):
    binary, env = program(home, active)
    subprocess.run([binary, *args], env=env, check=True, stdout=subprocess.DEVNULL)


def restore(data, home, journal):
    active = journal["previous"]
    name = journal["backup"]
    ensure(re.fullmatch("WeComArchive-backup-[0-9-]+-[a-f0-9]{32}", name))
    backup = home / name
    maintenance(home, active, "verify", backup)
    replacement = home / ("restore-" + uuid.uuid4().hex)
    shutil.copytree(backup / "serverData", replacement)
    replacement.chmod(0o700)
    if data.exists():
        with (data / "workspace.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            data.rename(home / ("failed-" + uuid.uuid4().hex))
    replacement.rename(data)
    sync_dir(data.parent)
    write_json(home / "active.json", active)
    (home / "pending.json").unlink()
    sync_dir(home)
    return active


def healthy(child, expected):
    address = os.getenv("WECOM_ARCHIVE_SERVER_LISTEN", "127.0.0.1:9812")
    host, port = address.rsplit(":", 1)
    host = host.strip("[]")
    host = {"0.0.0.0": "127.0.0.1", "::": "::1"}.get(host, host)
    deadline = time.monotonic() + 60
    while child.poll() is None and time.monotonic() < deadline:
        try:
            with contextlib.closing(http.client.HTTPConnection(host, int(port), timeout=2)) as conn:
                conn.request("GET", "/api/v1/health")
                reply = conn.getresponse()
                result = json.loads(reply.read(4096))
                if reply.status == 200 and result["version"] == expected and result["status"] == "ok":
                    return child.poll() is None
        except (OSError, http.client.HTTPException, ValueError, KeyError):
            pass
        time.sleep(0.25)
    return False


class Supervisor:
    def __init__(self, home, data, executor, control):
        self.home, self.data, self.executor = home, data, executor
        self.pending = home / "pending.json"
        self.pointer = home / "active.json"
        self.active = json.loads(self.pointer.read_bytes()) if self.pointer.exists() else None
        self.status = {"phase": "idle"}
        if self.pending.exists():
            self.active = restore(data, home, json.loads(self.pending.read_bytes()))
            self.status = {"phase": "rolledBack"}
        self.future = None
        self.child = None
        self.stopping = False
        self.offer = None
        self.socket = control
        self.template = bool(os.getenv("WECOM_ARCHIVE_COLLECTOR_TEMPLATE"))

    def start(self, active, trial=False):
        binary, env = program(self.home, active)
        env["WECOM_ARCHIVE_UPDATE_SOCKET"] = str(self.socket)
        if trial:
            env["WECOM_ARCHIVE_TRIAL"] = str(self.pending)
        return subprocess.Popen([binary, "serve"], env=env)

    def command(self, request):
        action = request["action"]
        if action == "status":
            return self.status
        if self.future is None and action == "check":
            self.offer = None
            self.status = {"phase": "checking"}
            self.future = self.executor.submit(check, self.version, self.template)
        elif (self.future is None and self.offer and action == "install"
              and self.status["phase"] == "available"
              and request.get("confirmation") == self.status["confirmation"]
              and request.get("version") == self.offer[0] and time.monotonic() < self.expires):
            self.status = {"phase": "downloading", "version": self.offer[0]}
            self.future = self.executor.submit(stage, self.home, self.offer)
            self.offer = None
        else:
            return {"conflict": True}
        return self.status

    def progress(self):
        if not self.future or not self.future.done():
            return
        task, self.future = self.future, None
        try:
            result = task.result()
        except Exception:
            self.status = {"phase": "checkFailed" if self.status["phase"] == "checking" else "downloadFailed"}
            return
        if self.status["phase"] == "checking":
            self.offer = result
            self.expires = time.monotonic() + 900
            self.status = ({"phase": "available", "version": result[0], "confirmation": str(uuid.uuid4())}
                           if result else {"phase": "latest"})
            return
        self.install(result)

    def install(self, candidate):
        self.status = {"phase": "draining", "version": candidate["version"]}
        self.child.send_signal(signal.SIGUSR1)
        if self.child.wait() or self.stopping:
            self.status = {"phase": "stopFailed"}
            if not self.stopping:
                self.child = self.start(self.active)
            return
        try:
            before = set(self.home.glob("WeComArchive-backup-*"))
            maintenance(self.home, self.active, "backup", self.home)
            backup, = set(self.home.glob("WeComArchive-backup-*")) - before
            maintenance(self.home, self.active, "verify", backup)
            ensure(not self.stopping)
            write_json(self.pending, {"previous": self.active, "backup": backup.name})
        except Exception:
            self.status = {"phase": "backupFailed"}
            if not self.stopping:
                self.child = self.start(self.active)
            return
        try:
            self.child = self.start(candidate, trial=True)
            ensure(healthy(self.child, candidate["version"]) and not self.stopping)
            write_json(self.pointer, candidate)
            self.pending.unlink()
        except Exception:
            if self.child.poll() is None:
                self.child.terminate()
                self.child.wait()
            self.active = restore(self.data, self.home, json.loads(self.pending.read_bytes()))
            if not self.stopping:
                self.child = self.start(self.active)
            self.status = {"phase": "rolledBack"}
            return
        sync_dir(self.home)
        self.active = candidate
        self.version = candidate["version"]
        self.status = {"phase": "completed", "version": self.version}

    def stop(self, *_):
        self.stopping = True
        if self.child and self.child.poll() is None:
            self.child.terminate()

    def run(self):
        signal.signal(signal.SIGTERM, self.stop)
        signal.signal(signal.SIGINT, self.stop)
        self.version = binary_version(program(self.home, self.active)[0])
        self.socket.unlink(missing_ok=True)
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(self.socket))
            listener.listen()
            listener.settimeout(0.25)
            self.child = self.start(self.active)
            try:
                while not self.stopping and self.child.poll() is None:
                    self.progress()
                    try:
                        connection, _ = listener.accept()
                    except TimeoutError:
                        continue
                    with connection:
                        connection.settimeout(1)
                        try:
                            with connection.makefile("rb") as stream:
                                command = json.loads(stream.read(1024))
                            connection.sendall(json.dumps(self.command(command)).encode())
                        except (OSError, ValueError, KeyError, TypeError):
                            pass
            finally:
                self.stop()
                self.socket.unlink(missing_ok=True)
                self.child.wait()
        return self.child.returncode


def main(args):
    os.umask(0o077)
    data = Path(os.environ["WECOM_ARCHIVE_SERVER_DATA"])
    ensure(data.is_absolute() and data == data.resolve() and data.name)
    home = data.with_name("." + data.name + "-updates")
    if args and args != ["serve"]:
        pointer = home / "active.json"
        active = json.loads(pointer.read_bytes()) if pointer.exists() else None
        binary, env = program(home, active)
        os.execve(binary, [str(binary), *args], env)
    home.mkdir(mode=0o700, exist_ok=True)
    ensure(not home.is_symlink() and home.stat().st_uid == os.getuid() and not home.stat().st_mode & 0o077)
    with (home / "manager.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        # AF_UNIX paths must stay short, including when serving a dated restore directory.
        with tempfile.TemporaryDirectory(prefix="wca-", dir="/tmp") as runtime:
            with concurrent.futures.ThreadPoolExecutor(max_workers=1) as executor:
                return Supervisor(home, data, executor, Path(runtime) / "control.sock").run()


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except Exception:
        sys.exit("升级管理程序启动或恢复失败，请检查运行目录、端口和备份。")
