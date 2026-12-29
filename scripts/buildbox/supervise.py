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
import os
import signal
import stat
import subprocess
import sys
import time
from collections import deque

PR_SET_CHILD_SUBREAPER = 36
GRACE_SECONDS = 1  # for processes that are about to end when the command ends
GUARD_STATUS = 125
MIB = 1024 * 1024
APART_SECONDS = 5  # runs that waited for memory start at least this far apart
START_SECONDS = 60  # a command needs about this long before its memory shows in MemAvailable
WINDOW_SECONDS = 60  # "grows now" means: in this time
GROWS_BYTES = 100 * MIB  # less than this in the window is not the run that fills the disk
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


def parse_docker_size(text):
    """Parses a human size from `docker system df -v` (e.g. '0B', '62.4MB', '1.5GiB')."""
    text = text.strip()
    units = (
        ("TiB", 1024**4),
        ("GiB", 1024**3),
        ("MiB", 1024**2),
        ("KiB", 1024),
        ("TB", 1000**4),
        ("GB", 1000**3),
        ("MB", 1000**2),
        ("kB", 1000),
        ("KB", 1000),
        ("B", 1),
    )
    for suffix, mult in units:
        if text.endswith(suffix):
            try:
                return int(float(text[: -len(suffix)]) * mult)
            except ValueError:
                return 0
    return 0


def docker_volume_bytes(name, run):
    """Bytes in the Docker volumes of this key's containers and this run, or None on error."""
    def run_docker(*args):
        try:
            r = subprocess.run(
                ["docker", *args],
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
                timeout=10,
            )
        except (OSError, subprocess.SubprocessError):
            return None
        return r.stdout if r.returncode == 0 else None

    containers, vols = set(), set()
    for flt in (
        f"label=ruum.buildbox.name={name}" if name else None,
        f"label=ruum.buildbox.run={run}" if run else None,
    ):
        if not flt:
            continue
        out = run_docker("ps", "-aq", "--filter", flt)
        if out is None:
            return None
        containers.update(out.split())
    if run:
        out = run_docker("volume", "ls", "-q", "--filter", f"label=ruum.buildbox.run={run}")
        if out is None:
            return None
        vols.update(out.split())
    if containers:
        out = run_docker(
            "inspect",
            "--format",
            '{{range .Mounts}}{{if eq .Type "volume"}}{{.Name}}\n{{end}}{{end}}',
            *sorted(containers),
        )
        if out is None:
            return None
        vols.update(out.split())
    if not vols:
        return 0
    df = run_docker("system", "df", "-v")
    if df is None:
        return None
    total = 0
    in_volumes = False
    for line in df.splitlines():
        if line.startswith("VOLUME NAME"):
            in_volumes = True
            continue
        if in_volumes:
            if not line.strip():
                break
            parts = line.split()
            if len(parts) >= 3 and parts[0] in vols:
                total += parse_docker_size(parts[-1])
    return total


class Guard:
    """Finds the reason to stop the run, if there is one."""

    def __init__(self, shared, run=""):
        self.shared = shared
        self.name = os.environ.get("BUILDBOX_NAME", "")
        self.run = run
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
        self.first_volumes = None
        self.last_volumes = 0
        self.first = self.measure()
        self.volume_growth()
        self.seen = deque([(time.monotonic(), 0)])
        self.next = time.monotonic() + self.poll

    def volume_growth(self):
        if not (self.max_volume or self.min_free):
            return 0
        measured = docker_volume_bytes(self.name, self.run)
        if measured is not None:
            if self.first_volumes is None:
                self.first_volumes = measured
            self.last_volumes = measured
        if self.first_volumes is None:
            return 0
        return max(self.last_volumes - self.first_volumes, 0)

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
        volumes = self.volume_growth()
        now = time.monotonic()
        self.next = now + self.poll
        if self.max_target and target > self.max_target:
            return f"its cargo target grew by {target // MIB} MiB (BUILDBOX_MAX_TARGET_MB={self.max_target // MIB:.0f})"
        if self.max_disk and rest > self.max_disk:
            return f"its worktree and TMPDIR grew by {rest // MIB} MiB (BUILDBOX_MAX_DISK_MB={self.max_disk // MIB:.0f})"
        if self.max_volume and volumes > self.max_volume:
            return (
                f"its Docker volumes grew by {volumes // MIB} MiB"
                f" (total {self.last_volumes // MIB} MiB, BUILDBOX_MAX_VOLUME_MB={self.max_volume // MIB:.0f})"
            )
        return self.fills_the_disk(now, looked, target + rest + volumes + output, volumes) if self.min_free else None

    def fills_the_disk(self, now, looked, total, volumes=0):
        """Under the floor only the run that grows most now is stopped, one per window."""
        self.seen.append((now, total))
        while len(self.seen) > 2 and self.seen[1][0] <= now - WINDOW_SECONDS:
            self.seen.popleft()
        grown = total - self.seen[0][1]
        self.shared.tell_growth(grown, looked)
        free = self.free()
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
        vol_note = (
            f" (Docker volumes grew by {volumes // MIB} MiB, total {self.last_volumes // MIB} MiB)"
            if volumes >= MIB
            else ""
        )
        return (
            f"only {free // MIB} MiB of disk are free (BUILDBOX_MIN_FREE_DISK_MB={self.min_free // MIB:.0f}),"
            f" and this run grows most: {grown // MIB} MiB in the last minute{vol_note}"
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
    for s in (signal.SIGTERM, signal.SIGINT):
        signal.signal(s, lambda signum, _: stopped.append(signum))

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

    guard = Guard(shared, run)  # before the wait: it reads the whole target, and the start must follow the wait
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
