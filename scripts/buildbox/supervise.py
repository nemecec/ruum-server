# The leader of one run of run.sh on the build server (cards OPS-10 and INFRA-48). Linux only.
#
#   supervise.py <run ID> <pid file> <run file> <runs folder> <sweep script> <command...>
#
# It starts the command, writes its status, and lives until every process that the command started
# has ended. For that it is a "child subreaper" (prctl(2)): a process whose parent ends becomes a
# child of this one, whatever it did to its session, process group or environment. So "no child
# left" means that no descendant is left, and only then does the sweep remove what the run made in
# Docker. While this process lives, the run is alive (runid.sh): its name stays taken.
#
# Before the start it waits for free memory (backlog B-78). While the command runs it watches what
# the run writes (backlog O-100). A run that a guard did not start, or stopped, ends with
# GUARD_STATUS. run.sh describes the settings (BUILDBOX_MIN_FREE_MB and so on); 0 turns a guard off.
import ctypes
import fcntl
import glob
import http.client
import json
import os
import signal
import socket
import stat
import subprocess
import sys
import threading
import time
import urllib.parse
from collections import deque

PR_SET_CHILD_SUBREAPER = 36
GRACE_SECONDS = 1  # for processes that are about to end when the command ends
GUARD_STATUS = 125
MIB = 1024 * 1024
APART_SECONDS = 5  # runs that waited for memory start at least this far apart
START_SECONDS = 60  # a command needs about this long before its memory shows in MemAvailable
WINDOW_SECONDS = 60  # "grows now" means: in this time
GROWS_BYTES = 100 * MIB  # less than this in the window is not the run that fills the disk
DOCKER_SECONDS = 600  # a busy server needs minutes to read its volumes
DOCKER_QUICK_SECONDS = 20  # for the short questions before the command, which waits for them
DOCKER_BYTES = 4 * MIB  # of one answer; the largest was 0.1 MiB with 26 volumes
ANSWER_SECONDS = 30  # under the floor, so long at most for every other run to say what it wrote


def write(path, text):
    # Renamed, so that a reader sees all of it or nothing.
    with open(path + ".new", "w") as f:
        f.write(text + "\n")
    os.rename(path + ".new", path)


def say(text):
    # Standard error is a file on the disk that may be full. A message is never worth the guard, and
    # a buffer that cannot be written would change the exit status at the end.
    try:
        os.write(2, f"buildbox: {text}\n".encode())
    except OSError:
        pass


def setting(name, default):
    return float(os.environ.get(name) or default)


def alive(pid):
    return os.path.exists(f"/proc/{pid}")


def wrote(pid, path):
    """Whether the live process `pid` can have written the file. PIDs come back: a process that
    started after the file was written (with a minute of room for the clock) is another one."""
    try:
        with open(f"/proc/{pid}/stat", "rb") as f:
            started = int(f.read().rpartition(b") ")[2].split()[19]) / os.sysconf("SC_CLK_TCK")
        written = time.time() - os.stat(path).st_mtime
    except (OSError, IndexError, ValueError):
        return False
    return time.clock_gettime(time.CLOCK_BOOTTIME) - started > written - 60


class Stopped(BaseException):
    """A signal came while the leader waited for Docker before the start."""


class Shared:
    """What the runs of all names tell one another, in a folder of its own. What a run needs to
    write while the disk is full is there from the start: nothing then needs new space."""

    def __init__(self):
        self.dir = os.path.expanduser("~/w/.buildbox")
        os.makedirs(self.dir, mode=0o700, exist_ok=True)
        self.growth = f"{self.dir}/growth.{os.getpid()}"
        self.stopped = f"{self.dir}/stopped"  # its time: when a run was stopped last
        self.started = f"{self.dir}/started"  # its time: when a run that had waited for memory started last
        for path in (self.stopped, self.started):
            try:
                os.close(os.open(path, os.O_CREAT | os.O_EXCL, 0o600))
                os.utime(path, (0, 0))
            except FileExistsError:
                pass
        self.start = f"{self.dir}/start.{os.getpid()}"  # its time: when the command started
        write(self.start, "")
        os.utime(self.start, (0, 0))
        write(self.growth, f"{0:020d}")
        self.growth_fd = os.open(self.growth, os.O_WRONLY)

    def tell_growth(self, grown, looked):
        """`looked`: when the look began that found it. It becomes the time of the note."""
        os.pwrite(self.growth_fd, f"{max(grown, 0):020d}".encode(), 0)
        os.utime(self.growth_fd, (looked, looked))

    def forget(self):
        for path in (self.growth, self.start):
            try:
                os.unlink(path)
            except OSError:
                pass

    def lock(self):
        """Held until the file that it returns is closed."""
        f = open(f"{self.dir}/lock", "w")
        fcntl.flock(f, fcntl.LOCK_EX)
        return f

    def older_runs(self):
        """The PID files of live runs of a run.sh that writes nothing here."""
        for path in glob.glob(os.path.expanduser("~/w/.*.pid")):
            try:
                with open(path) as f:
                    pid = f.read().strip()
            except OSError:
                continue
            if pid.isdigit() and wrote(pid, path) and not os.path.exists(f"{self.dir}/growth.{pid}"):
                yield path

    def other_starts(self):
        """How many other live runs started their command in the last START_SECONDS."""
        count = 0
        for path in self.older_runs():
            try:
                count += time.time() - os.stat(path).st_mtime < START_SECONDS
            except OSError:
                pass
        for path in glob.glob(f"{self.dir}/start.*"):
            pid = path.rsplit(".", 1)[1]
            if path == self.start or not pid.isdigit():
                continue
            try:
                if not alive(pid):
                    os.unlink(path)
                elif time.time() - os.stat(path).st_mtime < START_SECONDS:
                    count += 1
            except OSError:
                pass
        return count

    def others_growth(self):
        most = 0
        for path in glob.glob(f"{self.dir}/growth.*"):
            pid = path.rsplit(".", 1)[1]
            if path == self.growth or not pid.isdigit():
                continue
            try:
                if not alive(pid):
                    os.unlink(path)
                elif time.time() - os.stat(path).st_mtime < WINDOW_SECONDS:
                    with open(path) as f:
                        most = max(most, int(f.read()))
            except (OSError, ValueError):
                pass
        return most

    def all_told(self, since):
        """Whether every other run whose command runs has looked at its disk after `since`."""
        for path in glob.glob(f"{self.dir}/growth.*"):
            pid = path.rsplit(".", 1)[1]
            if path == self.growth or not pid.isdigit() or not wrote(pid, path):
                continue
            try:
                # The start note has the time 0 until the command starts.
                if os.stat(f"{self.dir}/start.{pid}").st_mtime > 0 and os.stat(path).st_mtime < since:
                    return False
            except OSError:
                pass  # it ended meanwhile
        return True

    def started_lately(self):
        """Also true when that run has ended already."""
        return 0 <= time.time() - os.stat(self.started).st_mtime < APART_SECONDS

    def stopped_lately(self):
        return time.time() - os.stat(self.stopped).st_mtime < WINDOW_SECONDS


def mem_available_mb():
    with open(os.environ.get("BUILDBOX_MEMINFO") or "/proc/meminfo") as f:
        for line in f:
            if line.startswith("MemAvailable:"):
                return int(line.split()[1]) // 1024
    raise ValueError("no MemAvailable")


def wait_for_memory(shared, stopped):
    """Whether the command may start: False after a signal, or when the wait took too long.

    A run that has just started does not use its memory yet. So each start of the last
    START_SECONDS reserves the same amount again. Runs that waited also start APART_SECONDS
    from one another, however much memory is free."""
    least = int(setting("BUILDBOX_MIN_FREE_MB", 10240))
    longest = setting("BUILDBOX_MEM_WAIT_SECONDS", 3600)
    poll = setting("BUILDBOX_MEM_POLL", 10)
    began = time.monotonic()
    said = None
    while not stopped:
        with shared.lock():
            starts = shared.other_starts()
            need = least * (1 + starts)
            free = mem_available_mb()
            apart = said is None or not shared.started_lately()
            if least == 0 or (free >= need and apart):
                os.utime(shared.start)
                if said is not None:  # one that did not wait must not put off those that do
                    os.utime(shared.started)
                    say(f"{free} MiB of memory are free now; the command starts")
                return True
        now = time.monotonic()
        state = f"{free} MiB are free, {need} MiB needed ({starts} other runs have just started)"
        if now - began >= longest and free < need:  # with enough memory it only waits for its turn
            say(
                f"no free memory for {longest:.0f} s: {state}. The command did not start; try again"
                " later (BUILDBOX_MEM_WAIT_SECONDS, BUILDBOX_MIN_FREE_MB)"
            )
            return False
        if said is None or now - said >= 600:
            say(f"waiting for free memory, for up to {longest:.0f} s: {state}")
            said = now
        end = now + poll
        while not stopped and time.monotonic() < end:
            time.sleep(0.1)
    return False


def disk_bytes(paths):
    """The disk space of the paths and all below them. No symlink is followed, and a file with many
    links (cargo makes them) counts once."""
    total, seen, todo = 0, set(), list(paths)
    while todo:
        path = todo.pop()
        try:
            st = os.lstat(path)
            if stat.S_ISDIR(st.st_mode):
                total += st.st_blocks * 512
                todo += [f"{path}/{name}" for name in os.listdir(path)]
            elif st.st_nlink == 1 or (st.st_dev, st.st_ino) not in seen:
                seen.add((st.st_dev, st.st_ino))
                total += st.st_blocks * 512
        except OSError:
            pass  # gone meanwhile
    return total


class DockerSocket(http.client.HTTPConnection):
    """The API of Docker. No docker command: the leader reaps every child process itself."""

    def __init__(self, seconds):
        super().__init__("docker", timeout=seconds)

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(os.environ.get("BUILDBOX_DOCKER_SOCK") or "/var/run/docker.sock")


def docker(method, path, body=None, seconds=DOCKER_SECONDS):
    """The answer of Docker, in bytes. The containers and volumes of every run are in it, so its size
    has a limit: many leaders ask at the same time, and each must live."""
    api = DockerSocket(seconds)
    try:
        api.request(method, path, body and json.dumps(body), {"Content-Type": "application/json"} if body else {})
        answer = api.getresponse()
        if answer.status not in (200, 201):
            raise ValueError(f"Docker answers {answer.status}")
        data = answer.read(DOCKER_BYTES + 1)
        if len(data) > DOCKER_BYTES:
            raise ValueError(f"Docker answers with more than {DOCKER_BYTES // MIB} MiB")
        return data
    finally:
        api.close()


def docker_get(path, seconds=DOCKER_SECONDS, **query):
    return json.loads(docker("GET", f"{path}?{urllib.parse.urlencode(query)}", seconds=seconds))


def volume_mounts(container):
    return [m for m in container.get("Mounts") or [] if m.get("Type") == "volume"]


def read_containers(name, run, own, shared, seconds=DOCKER_SECONDS):
    """All containers. The volumes of this run's own ones, with its label or that of its name, go into
    `own`, those of all others into `shared`: at once, so it stays known when a later question fails."""
    containers = docker_get("/containers/json", seconds, all=1)
    for container in containers:
        labels = container.get("Labels") or {}
        ours = labels.get("ruum.buildbox.run") == run or (name and labels.get("ruum.buildbox.name") == name)
        (own if ours else shared).update(m.get("Name") for m in volume_mounts(container))
    return containers


def volumes_before(name, run, shared):
    """Before the command starts: the names of all volumes, and the bytes in those of the databases
    of this name. The databases measure their own (some 0.1 s), because Docker always reads every
    volume of the server."""
    containers = read_containers(name, run, set(), shared, DOCKER_QUICK_SECONDS)
    names = {v["Name"] for v in docker_get("/volumes", DOCKER_QUICK_SECONDS).get("Volumes") or []}
    sizes = {}
    for container in containers:
        labels = container.get("Labels") or {}
        if not name or labels.get("ruum.buildbox.name") != name or container.get("State") != "running":
            continue
        for mount in volume_mounts(container):
            du = ["sh", "-c", 'du -sb "$1" 2>/dev/null | cut -f1', "du", mount["Destination"]]
            try:
                made = docker(
                    "POST",
                    f"/containers/{container['Id']}/exec",
                    {"AttachStdout": True, "Tty": True, "User": "0", "Cmd": du},
                    DOCKER_QUICK_SECONDS,
                )
                start = f"/exec/{json.loads(made)['Id']}/start"
                sizes[mount["Name"]] = int(docker("POST", start, {"Tty": True}, DOCKER_QUICK_SECONDS))
            except Exception as e:  # its first look counts instead
                say(f"the volume of a database is not measured before the command: {e}")
    return names, sizes


def volume_sizes(name, run, shared):
    """Bytes of each Docker volume that is this run's own, and of each other one; and which of them
    have the label of the run. Its own are those with the label of the run, and the unnamed ones of
    the containers with the label of the run or of its name (its databases). A volume in `shared`,
    or one with a name and without that label, can grow by somebody else's work, so it is not its
    own. What others use now is added to `shared`."""
    own = set()
    # Before and after, because the measurement takes long and containers come and go meanwhile.
    read_containers(name, run, own, shared)
    volumes = docker_get("/system/df", type="volume").get("Volumes") or []
    read_containers(name, run, own, shared)
    mine, rest, made = {}, {}, set()
    for volume in volumes:
        labels = volume.get("Labels") or {}
        unnamed = "com.docker.volume.anonymous" in labels
        if labels.get("ruum.buildbox.run") == run:
            made.add(volume["Name"])
        ours = volume["Name"] not in shared and (volume["Name"] in made or (unnamed and volume["Name"] in own))
        size = (volume.get("UsageData") or {}).get("Size", -1)
        if size >= 0:
            (mine if ours else rest)[volume["Name"]] = size
        elif ours:  # counted as 0 it would look like growth when it is known again
            raise ValueError(f"Docker does not know the size of {volume['Name']}")
    return mine, rest, made


class Volumes:
    """How much the volumes of this run grew. Docker needs seconds to measure (it reads every volume
    of the server), so a thread asks it and the other guards never wait for that.

    A volume that somebody else was seen to use never counts again: what they wrote after the last
    look, before they left, cannot be told from what this run wrote."""

    def __init__(self, name, run, poll):
        """Before the command starts."""
        self.name, self.run, self.poll = name, run, poll
        self.grown = 0
        self.total = 0
        self.looked = 0  # when the last look began that has an answer
        self.now = threading.Event()  # set: look again at once
        self.said = False
        self.there = None  # the volumes from before the command, if Docker said them
        self.before = {}  # the size of each volume before this run wrote to it
        self.shared = set()  # the volumes that somebody else was seen to use, ever
        try:
            self.there, self.before = volumes_before(name, run, self.shared)
        except Exception as e:  # the guard fails, not the run
            self.not_measured(e)

    def start(self):
        threading.Thread(target=self.watch, daemon=True).start()

    def not_measured(self, e):
        if not self.said:
            say(f"the volumes of this run are not measured: {e}")
            self.said = True

    def watch(self):
        first = True
        while True:
            looked, began = time.time(), time.monotonic()
            try:
                mine, rest, made = volume_sizes(self.name, self.run, self.shared)
                self.before.update(rest)
                for name, size in mine.items():
                    # One that the run made was empty. One from before that nobody could measure
                    # then has the size of the first look.
                    old = name not in made and (first if self.there is None else name in self.there)
                    self.before.setdefault(name, size if old else 0)
                first = False
                self.grown = sum(max(size - self.before[name], 0) for name, size in mine.items())
                self.total, self.looked = sum(mine.values()), looked
            except Exception as e:  # the guard fails, not the run
                self.not_measured(e)
            # At most a quarter of the time goes into these looks.
            self.now.wait(max(self.poll, 3 * (time.monotonic() - began)))
            self.now.clear()


class Guard:
    """Finds the reason to stop the run, if there is one."""

    def __init__(self, shared):
        self.shared = shared
        self.worktree = os.environ["BUILDBOX_WORKTREE"]
        self.target = os.environ["CARGO_TARGET_DIR"]
        self.tmp = os.environ["TMPDIR"]
        self.max_output = setting("BUILDBOX_MAX_OUTPUT_MB", 256) * MIB
        self.max_target = setting("BUILDBOX_MAX_TARGET_MB", 102400) * MIB
        self.max_disk = setting("BUILDBOX_MAX_DISK_MB", 20480) * MIB
        self.max_volume = setting("BUILDBOX_MAX_VOLUME_MB", 20480) * MIB
        self.min_free = setting("BUILDBOX_MIN_FREE_DISK_MB", 10240) * MIB
        self.poll = setting("BUILDBOX_DISK_POLL", 10)
        self.said_older = False
        self.asked = None  # under the floor: since when this run waits for new notes of the others
        self.volumes = None
        self.first = self.measure()
        self.seen = deque([(time.monotonic(), 0)])
        self.next = time.monotonic() + self.poll

    def read_volumes(self, run):
        """Called before the command starts, so that all that it writes counts."""
        if self.max_volume or self.min_free:
            self.volumes = Volumes(os.environ.get("BUILDBOX_NAME", ""), run, self.poll)

    def watch_volumes(self):
        """Called when the command has started: a thread before that could disturb the fork."""
        if self.volumes:
            self.volumes.start()

    def measure(self):
        """Bytes of the cargo targets of this name, and of the rest of what is its own."""
        if not (self.max_target or self.max_disk or self.min_free):
            return 0, 0
        targets, rest = [self.target, self.target + ".work"], [self.tmp]
        # The targets of mutation checks, but not that of another name, as in `run.sh --stop`.
        worktrees = os.path.dirname(self.worktree)
        for path in glob.glob(glob.escape(self.target) + "-mut*"):
            if not os.path.exists(f"{worktrees}/{os.path.basename(path).removesuffix('.work')}"):
                targets.append(path)
        for entry in glob.glob(glob.escape(self.worktree) + "/*") + glob.glob(glob.escape(self.worktree) + "/.*"):
            (targets if os.path.basename(entry).startswith("target") else rest).append(entry)
        return disk_bytes(targets), disk_bytes(rest)

    def free(self):
        st = os.statvfs(self.worktree)
        return st.f_bavail * st.f_frsize

    def too_much(self):
        # Standard output and standard error of this process are the files of the run.
        output = os.fstat(1).st_size + os.fstat(2).st_size
        if self.max_output and output > self.max_output:
            return f"it wrote {output // MIB} MiB of output (BUILDBOX_MAX_OUTPUT_MB={self.max_output // MIB:.0f})"
        if time.monotonic() < self.next:
            return None
        looked = time.time()
        target, rest = (now - first for now, first in zip(self.measure(), self.first))
        in_volumes = 0
        if self.volumes:
            in_volumes = self.volumes.grown
            # The note to the others is as old as its oldest part. A Docker that does not answer must
            # not make it older and older: the others would no longer count this run.
            if looked - self.volumes.looked < ANSWER_SECONDS:
                looked = min(looked, self.volumes.looked)
        now = time.monotonic()
        self.next = now + self.poll
        if self.max_target and target > self.max_target:
            return f"its cargo target grew by {target // MIB} MiB (BUILDBOX_MAX_TARGET_MB={self.max_target // MIB:.0f})"
        if self.max_disk and rest > self.max_disk:
            return f"its worktree and TMPDIR grew by {rest // MIB} MiB (BUILDBOX_MAX_DISK_MB={self.max_disk // MIB:.0f})"
        if self.max_volume and in_volumes > self.max_volume:
            return (
                f"its Docker volumes grew by {in_volumes // MIB} MiB to {self.volumes.total // MIB} MiB"
                f" (BUILDBOX_MAX_VOLUME_MB={self.max_volume // MIB:.0f}); --reset-db empties its databases"
            )
        return self.fills_the_disk(now, looked, target + rest + in_volumes + output) if self.min_free else None

    def fills_the_disk(self, now, looked, total):
        """Under the floor only the run that grows most now is stopped, one per window."""
        self.seen.append((now, total))
        while len(self.seen) > 2 and self.seen[1][0] <= now - WINDOW_SECONDS:
            self.seen.popleft()
        grown = total - self.seen[0][1]
        self.shared.tell_growth(grown, looked)
        free = self.free()
        if free < self.min_free and self.volumes:
            self.volumes.now.set()
        if free >= self.min_free or grown < GROWS_BYTES:
            self.asked = None
            return None
        # Not at this look: every other run must first tell what it wrote until now. One that does not
        # (its look takes long, or its floor is off) counts with its last note.
        if self.asked is None:
            self.asked = time.time()
            return None
        if time.time() - self.asked < ANSWER_SECONDS and not self.shared.all_told(self.asked):
            return None
        self.asked = None  # the next decision needs new notes again
        with self.shared.lock():
            if self.shared.stopped_lately() or self.shared.others_growth() > grown:
                return None
            older = next(self.shared.older_runs(), None)  # nobody knows how much it writes
            if older:
                if not self.said_older:
                    name = os.path.basename(older)[1:].removesuffix(".pid")
                    say(f"the disk is almost full; nothing is stopped, because {name} runs with an older run.sh")
                self.said_older = True
                return None
            os.utime(self.shared.stopped)  # when this fails, this run is not stopped
        volumes = f"; its Docker volumes hold {self.volumes.total // MIB} MiB" if self.volumes and self.volumes.grown else ""
        return (
            f"only {free // MIB} MiB of disk are free (BUILDBOX_MIN_FREE_DISK_MB={self.min_free // MIB:.0f}),"
            f" and this run grows most: {grown // MIB} MiB in the last minute{volumes}"
        )


def children_left():
    """Reaps what has ended; whether a child still runs."""
    try:
        while True:
            if os.waitpid(-1, os.WNOHANG)[0] == 0:
                return True
    except ChildProcessError:
        return False


def descendants():
    """The processes below this one, read without a fork: a fork can fail when memory is short."""
    parent = {}
    for pid in filter(str.isdigit, os.listdir("/proc")):
        try:
            with open(f"/proc/{pid}/stat", "rb") as f:
                parent[int(pid)] = int(f.read().rpartition(b") ")[2].split()[1])
        except (OSError, IndexError, ValueError):
            pass
    found, level = [], [os.getpid()]
    while level:
        level = [p for p, up in parent.items() if up in level]
        found += level
    return found


def stop_all(grace):
    """Ends every process of the run: SIGTERM, then SIGKILL again and again."""
    sig, end = signal.SIGTERM, time.monotonic() + grace
    while True:
        for pid in descendants():
            try:
                os.kill(pid, sig)
            except OSError:
                pass
        while (left := children_left()) and (sig == signal.SIGTERM and time.monotonic() < end):
            time.sleep(0.05)
        if not left:
            return
        sig = signal.SIGKILL
        time.sleep(0.1)


def main(run, pidfile, runfile, runs, sweep, *command):
    if ctypes.CDLL(None, use_errno=True).prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) != 0:
        sys.exit("buildbox: prctl(PR_SET_CHILD_SUBREAPER) failed; the command does not start")

    # A signal is for the command. It reaches the whole process group, this process too, which
    # stays to write the status.
    stopped = []
    asking = []  # not empty: a signal also ends the questions to Docker, once

    def on_signal(signum, _):
        stopped.append(signum)
        if asking:
            asking.clear()
            raise Stopped

    for s in (signal.SIGTERM, signal.SIGINT):
        signal.signal(s, on_signal)

    shared = Shared()  # before the PID file: a run without a note here is one of an older run.sh
    # The run file last: run.sh takes it as "the command starts", and may send a signal then.
    write(pidfile, str(os.getpid()))
    write(runfile, run)
    out = os.path.join(runs, run)

    # The place for the status is taken now: a run that fills the disk must still get its status.
    with open(out + ".status.new", "w") as f:
        f.write(" " * 8)

    def write_status(code):
        # Later again: the file has its place already, so it is written where it is.
        path = out + (".status.new" if os.path.exists(out + ".status.new") else ".status")
        with open(path, "r+") as f:
            f.write(f"{code}\n")
            f.truncate()
        os.rename(path, out + ".status")

    def end(code):
        subprocess.run(["bash", sweep, "--run", run])
        write_status(code)
        os.unlink(pidfile)
        shared.forget()

    guard = Guard(shared)  # before the wait: it reads the whole target, and the start must follow the wait
    try:
        asking.append(True)
        if not stopped:
            guard.read_volumes(run)
        asking.clear()
    except Stopped:
        pass  # wait_for_memory says so
    if not wait_for_memory(shared, stopped):
        return end(128 + stopped[0] if stopped else GUARD_STATUS)
    if guard.min_free and guard.free() < guard.min_free:
        say(
            f"only {guard.free() // MIB} MiB of disk are free, {guard.min_free // MIB:.0f} MiB needed"
            " (BUILDBOX_MIN_FREE_DISK_MB). The command did not start"
        )
        return end(GUARD_STATUS)

    # A signal comes either before this, and nothing starts, or when the command is there.
    signals = {signal.SIGTERM, signal.SIGINT}
    signal.pthread_sigmask(signal.SIG_BLOCK, signals)
    if stopped or signal.sigpending() & signals:
        signal.pthread_sigmask(signal.SIG_UNBLOCK, signals)
        return end(128 + stopped[0])
    # Through bash, so that a command that is not found gives 127 and its usual message.
    child = subprocess.Popen(
        ["bash", "-c", '"$@"', "buildbox-run", *command],
        env={**os.environ, "BUILDBOX_RUN": run},
        preexec_fn=lambda: signal.pthread_sigmask(signal.SIG_UNBLOCK, signals),
    )
    signal.pthread_sigmask(signal.SIG_UNBLOCK, signals)
    guard.watch_volumes()
    code = None
    if stopped:  # it came while the command started, which may not have got it
        stop_all(setting("BUILDBOX_LIMIT_KILL_GRACE", 5))
        code = 128 + stopped[0]

    def stop_when_too_much():
        try:
            reason = guard.too_much()
        except OSError as e:  # the guard fails, not the run
            say(f"the disk guard failed: {e}")
            return None
        if reason:
            say(f"the command is stopped: {reason}")
            stop_all(setting("BUILDBOX_LIMIT_KILL_GRACE", 5))
        return reason

    while code is None:
        pid, status = os.waitpid(-1, os.WNOHANG)
        if pid == child.pid:
            code = os.waitstatus_to_exitcode(status)
            code = 128 - code if code < 0 else code
        elif stop_when_too_much():
            code = GUARD_STATUS
        elif pid == 0:
            time.sleep(0.1)

    until = time.monotonic() + GRACE_SECONDS
    while (left := children_left()) and time.monotonic() < until:
        time.sleep(0.05)
    if left:
        say(
            "the command left processes running; the name and its containers stay"
            " taken until they end (--kill)"
        )
        write_status(code)
        os.close(os.open(out + ".left", os.O_CREAT, 0o600))  # `follow` does not wait for them
        while children_left():
            if stop_when_too_much():  # the caller may have the first status; --status says this one
                write_status(GUARD_STATUS)
            time.sleep(0.2)
    if left:
        subprocess.run(["bash", sweep, "--run", run])
        os.unlink(pidfile)
        shared.forget()
    else:
        end(code)


main(*sys.argv[1:])
